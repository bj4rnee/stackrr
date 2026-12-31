//! Heavy work runs on a blocking thread, one job at a time. Its progress reaches the client as
//! progress notifications, and a canceled request stops it at the next frame.

use rmcp::RoleServer;
use rmcp::model::{ProgressNotificationParam, ProgressToken};
use rmcp::service::RequestContext;
use stackrr_core::{Progress, Stage};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

/// At most this many progress notifications per second.
const RATE: Duration = Duration::from_millis(250);

pub struct Reporter {
    tx: Option<mpsc::UnboundedSender<(f32, String)>>,
    cancel: Arc<AtomicBool>,
    last: Mutex<Option<(Instant, i32)>>,
    /// What runs now, shown with the stacker's stage.
    task: Mutex<String>,
    /// The part of the whole call the current task covers.
    span: Mutex<(f32, f32)>,
}

impl Reporter {
    fn new(tx: Option<mpsc::UnboundedSender<(f32, String)>>, cancel: Arc<AtomicBool>) -> Self {
        Self { tx, cancel, last: Mutex::new(None), task: Mutex::new(String::new()), span: Mutex::new((0.0, 1.0)) }
    }

    /// Name the next piece of work and the part `from..to` of the whole call it covers.
    pub fn task(&self, name: &str, from: f32, to: f32) {
        *self.task.lock().unwrap() = name.to_string();
        *self.span.lock().unwrap() = (from, to);
        self.step(from, name);
    }

    /// Report a step of work outside the stacker, `fraction` of the whole call. Only progress past
    /// the last report is sent: MCP wants it to grow with every notification, while parts of a job
    /// count from 0 again and worker threads report out of order.
    pub fn step(&self, fraction: f32, message: &str) {
        let Some(tx) = &self.tx else { return };
        let pct = (fraction.clamp(0.0, 1.0) * 100.0).round() as i32;
        let mut last = self.last.lock().unwrap();
        let due = last.is_none_or(|(t, p)| pct > p && (t.elapsed() >= RATE || pct == 100));
        if due {
            *last = Some((Instant::now(), pct));
            let _ = tx.send((fraction, message.to_string()));
        }
    }
}

#[cfg(all(test, unix))]
impl Reporter {
    /// A reporter that sends nothing and is never canceled.
    pub fn quiet() -> Self {
        Self::new(None, Arc::new(AtomicBool::new(false)))
    }
}

impl Progress for Reporter {
    fn report(&self, stage: Stage, fraction: f32) {
        let what = match stage {
            Stage::Convert => "converting raws",
            Stage::Analyze => "reading frames",
            Stage::Merge => "merging",
            Stage::Finish => "finishing",
        };
        let task = self.task.lock().unwrap().clone();
        let (from, to) = *self.span.lock().unwrap();
        let message = if task.is_empty() { what.to_string() } else { format!("{task}: {what}") };
        self.step(from + (to - from) * fraction, &message);
    }

    fn is_canceled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Run `work` on a blocking thread once no other heavy job runs. Progress goes to the client if
/// it asked for it, cancellation of the request reaches `work` through the reporter. Errors of
/// `work` are tool errors for the model to read.
pub async fn run_heavy<T: Send + 'static>(
    heavy: &Semaphore,
    ctx: &RequestContext<RoleServer>,
    work: impl FnOnce(&Reporter) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let _turn = heavy.acquire().await?;
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::unbounded_channel::<(f32, String)>();
    let token: Option<ProgressToken> = ctx.meta.get_progress_token();
    let forward = token.map(|token| {
        let peer = ctx.peer.clone();
        tokio::spawn(async move {
            while let Some((fraction, message)) = rx.recv().await {
                let p = ProgressNotificationParam::new(token.clone(), (fraction * 100.0).round() as f64).with_total(100.0).with_message(message);
                let _ = peer.notify_progress(p).await;
            }
        })
    });
    let watch = {
        let (ct, cancel) = (ctx.ct.clone(), cancel.clone());
        tokio::spawn(async move {
            ct.cancelled().await;
            cancel.store(true, Ordering::Relaxed);
        })
    };
    let reporter = Reporter::new(forward.as_ref().map(|_| tx), cancel);
    let result = tokio::task::spawn_blocking(move || work(&reporter)).await;
    watch.abort();
    if let Some(f) = forward {
        // the sender is gone with the reporter, so the forwarder ends after the last message
        let _ = f.await;
    }
    result.unwrap_or_else(|e| Err(anyhow::anyhow!("internal error in stackrr: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_only_grows() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let r = Reporter::new(Some(tx), Arc::new(AtomicBool::new(false)));
        r.task("Loading", 0.0, 0.5);
        // a part that restarts from 0 and a thread that reports late
        for f in [0.4, 0.9, 0.1, 0.5, 1.0] {
            std::thread::sleep(RATE);
            r.report(Stage::Analyze, f);
        }
        r.task("Stacking", 0.5, 1.0);
        drop(r);
        let mut sent = Vec::new();
        while let Ok((f, _)) = rx.try_recv() {
            sent.push((f * 100.0).round() as i32);
        }
        assert_eq!(sent, [0, 20, 45, 50]);
    }
}
