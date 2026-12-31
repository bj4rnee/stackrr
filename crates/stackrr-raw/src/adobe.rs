//! Adobe DNG Converter as an optional step before decoding: raws that rawler has no decoder for become
//! temporary DNGs, which decode like any other DNG. It is a separate app that the user installs. Only
//! a [`Decoder`](crate::Decoder) made with it looks for it and starts it.

use anyhow::{Context, Result, anyhow, ensure};
use stackrr_core::{Error, Progress, Stage};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// Files per run of the converter. Starting it takes longer than converting a few files, but a run
/// that is canceled or crashes loses all its files.
const BATCH: usize = 32;
/// Bytes of paths per run. Windows takes 32767 characters in a command line.
const BATCH_PATHS: usize = 24_000;
/// A run without new output for this long is stopped.
const STALL: Duration = Duration::from_secs(120);
/// Bytes of temporary DNGs kept, about 400 of 45 MP. The least recently used go first.
const LIMIT: u64 = 20 << 30;
/// Time between looks at a running converter.
const POLL: Duration = Duration::from_millis(25);

#[cfg(test)]
thread_local! {
    /// Calls of [`find`] on this thread.
    pub(crate) static LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where the converter's installer puts it. `None` on systems Adobe has no converter for.
fn installed() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some("/Applications/Adobe DNG Converter.app".into())
    } else if cfg!(windows) {
        std::env::var_os("ProgramFiles").map(|p| Path::new(&p).join("Adobe").join("Adobe DNG Converter").join("Adobe DNG Converter.exe"))
    } else {
        None
    }
}

/// The converter's program: `custom` (on macOS the app or the program in it), or where its
/// installer puts it. `None` if there is no such file.
pub fn find(custom: Option<&Path>) -> Option<PathBuf> {
    #[cfg(test)]
    LOOKUPS.set(LOOKUPS.get() + 1);
    let mut program = custom.map(Path::to_path_buf).or_else(installed)?;
    if cfg!(target_os = "macos") && program.is_dir() {
        program.push("Contents/MacOS/Adobe DNG Converter");
    }
    // a bare name would be looked up in PATH
    std::path::absolute(program).ok().filter(|p| p.is_file())
}

/// A source file and its state: a changed file has another key.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    /// Hash of the first 64 KB. Capture data, which differs between shots of same size and time.
    head: u64,
}

impl Key {
    fn of(path: &Path) -> std::io::Result<Self> {
        let path = std::path::absolute(path)?;
        let f = File::open(&path)?;
        let m = f.metadata()?;
        let mut head = Vec::new();
        f.take(1 << 16).read_to_end(&mut head)?;
        let mut h = DefaultHasher::new();
        head.hash(&mut h);
        Ok(Self { path, len: m.len(), modified: m.modified().ok(), head: h.finish() })
    }

    /// Name of the converters output.
    fn dng_name(&self) -> OsString {
        let mut name = self.path.file_stem().unwrap_or_default().to_os_string();
        name.push(".dng");
        name
    }
}

/// A temporary DNG, deleted with its last user.
pub(crate) struct Dng {
    pub path: PathBuf,
    size: u64,
}

impl Drop for Dng {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The folder for the DNGs of one [`Adobe`]. Its lock is free once the process is gone, however it
/// ended.
struct Session {
    dir: PathBuf,
    lock: File,
    names: usize,
}

impl Session {
    /// A new folder in `root`, after removing those left behind.
    fn new(root: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(root)?;
        // held until the new folder has its own lock, else another process could take it for a left one
        let all = File::create(root.join("lock"))?;
        all.lock()?;
        sweep(root);
        let mut n = 0;
        let dir = loop {
            let dir = root.join(format!("{}-{n}", std::process::id()));
            match fs::create_dir(&dir) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                r => break r.map(|_| dir)?,
            }
        };
        let lock = File::create(dir.join("lock"))?;
        lock.lock()?;
        Ok(Self { dir, lock, names: 0 })
    }

    fn new_path(&mut self, extension: &str) -> PathBuf {
        self.names += 1;
        self.dir.join(format!("{}{extension}", self.names))
    }

    fn remove(self) {
        // Windows deletes no open files
        drop(self.lock);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Removes the folders in `root` whose process is gone. The caller holds the lock of `root`.
fn sweep(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let left = File::open(dir.join("lock")).map_or(true, |f| f.try_lock().is_ok());
        if left {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

struct Made {
    /// The DNG, or why there is none.
    dng: Result<Arc<Dng>, String>,
    used: u64,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    made: HashMap<Key, Made>,
    /// Counts the uses of DNGs.
    clock: u64,
    /// The running converter.
    child: Option<Child>,
    closed: bool,
}

/// Why a conversion ends before all its files are done.
enum Stop {
    Canceled,
    /// The files left fail for the same reason.
    Failed(String),
}

/// Adobe DNG Converter and the DNGs it made, which are deleted on [`Adobe::close`] and with the last
/// user. One converter runs at a time.
pub(crate) struct Adobe {
    custom: Option<PathBuf>,
    root: PathBuf,
    limit: u64,
    stall: Duration,
    /// Held during a conversion.
    turn: Mutex<()>,
    state: Mutex<State>,
}

impl Adobe {
    /// `custom` is the converter's path if it is not where its installer puts it.
    pub fn new(custom: Option<PathBuf>) -> Self {
        Self::with(custom, std::env::temp_dir().join("stackrr-dng"), LIMIT, STALL)
    }

    pub fn with(custom: Option<PathBuf>, root: PathBuf, limit: u64, stall: Duration) -> Self {
        // a session that is just starting holds the lock and sweeps itself
        if let Ok(all) = File::open(root.join("lock"))
            && all.try_lock().is_ok()
        {
            sweep(&root);
        }
        Self { custom, root, limit, stall, turn: Mutex::new(()), state: Mutex::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Converts those of `files` that have no DNG yet, several per run. Files that fail are reported
    /// by [`Adobe::dng`] and tried again by the next call of this.
    pub fn prepare(&self, files: &[PathBuf], progress: &dyn Progress) -> stackrr_core::Result<()> {
        let keys: Vec<Key> = files.iter().filter_map(|f| Key::of(f).ok()).collect();
        self.state().made.retain(|k, m| m.dng.is_ok() || !keys.contains(k));
        self.convert(&keys, progress)
    }

    /// The DNG of `path`, made now if there is none.
    pub fn dng(&self, path: &Path) -> Result<Arc<Dng>> {
        let key = Key::of(path)?;
        if let Some(made) = self.made(&key) {
            return made.map_err(|e| anyhow!(e));
        }
        let off = "Adobe DNG Converter support was turned off";
        ensure!(!self.state().closed, off);
        find(self.custom.as_deref()).with_context(|| match &self.custom {
            Some(p) => format!("Adobe DNG Converter wasn't found at {}", p.display()),
            None => "Adobe DNG Converter wasn't found".into(),
        })?;
        self.convert(std::slice::from_ref(&key), &())?;
        let made = self.made(&key);
        ensure!(!self.state().closed, off);
        made.unwrap_or_else(|| Err("Adobe DNG Converter made no DNG".into())).map_err(|e| anyhow!(e))
    }

    /// Keeps `why` as the result for `path` and deletes its DNG.
    pub fn reject(&self, path: &Path, why: String) {
        if let Ok(key) = Key::of(path) {
            self.keep(&key, Err(why));
        }
    }

    /// Stops the running converter and deletes all DNGs. Nothing converts afterwards.
    pub fn close(&self) {
        self.stop();
        let mut st = self.state();
        st.closed = true;
        st.made.clear();
        if let Some(s) = st.session.take() {
            s.remove();
        }
    }

    /// What became of `key`, `None` if it has yet to be converted.
    fn made(&self, key: &Key) -> Option<Result<Arc<Dng>, String>> {
        let mut st = self.state();
        st.clock += 1;
        let clock = st.clock;
        let m = st.made.get_mut(key)?;
        m.used = clock;
        let made = m.dng.clone();
        // systems clean up their temporary folders
        if made.as_ref().is_ok_and(|d| !d.path.exists()) {
            st.made.remove(key);
            return None;
        }
        Some(made)
    }

    fn keep(&self, key: &Key, dng: Result<Arc<Dng>, String>) {
        let mut st = self.state();
        if st.closed {
            return;
        }
        st.clock += 1;
        let used = st.clock;
        st.made.retain(|k, _| k.path != key.path);
        st.made.insert(key.clone(), Made { dng, used });
        while st.made.len() > 1 && st.made.values().flat_map(|m| &m.dng).map(|d| d.size).sum::<u64>() > self.limit {
            let oldest = st.made.iter().filter(|(_, m)| m.dng.is_ok()).min_by_key(|(_, m)| m.used).map(|(k, _)| k.clone());
            oldest.and_then(|k| st.made.remove(&k));
        }
    }

    /// Deletes the DNGs of files other than `wanted`, `false` if there are none.
    fn make_room(&self, wanted: &[Key]) -> bool {
        let mut st = self.state();
        let before = st.made.len();
        st.made.retain(|k, m| m.dng.is_err() || wanted.contains(k));
        st.made.len() < before
    }

    fn convert(&self, wanted: &[Key], progress: &dyn Progress) -> stackrr_core::Result<()> {
        let _turn = loop {
            match self.turn.try_lock() {
                Ok(t) => break t,
                Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(TryLockError::WouldBlock) if progress.is_canceled() => return Err(Error::Canceled),
                Err(TryLockError::WouldBlock) => std::thread::sleep(POLL),
            }
        };
        let mut seen = HashSet::new();
        let todo: Vec<&Key> = wanted.iter().filter(|k| seen.insert(*k) && self.made(k).is_none()).collect();
        // `dng` tells of a closed or missing converter
        if todo.is_empty() || self.state().closed {
            return Ok(());
        }
        let Some(program) = find(self.custom.as_deref()) else { return Ok(()) };
        let total = todo.len() as f32;
        let mut done = 0;
        for batch in batches(&todo) {
            let run = Run { adobe: self, program: &program, wanted, progress, done, total };
            match run.batch(&batch) {
                Ok(()) => {
                    done += batch.len();
                    progress.report(Stage::Convert, done as f32 / total);
                }
                Err(Stop::Canceled) if progress.is_canceled() => return Err(Error::Canceled),
                // closed
                Err(Stop::Canceled) => return Ok(()),
                Err(Stop::Failed(why)) => {
                    for k in todo.iter().filter(|k| self.made(k).is_none()) {
                        self.keep(k, Err(why.clone()));
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    /// A new path in this session's folder.
    fn new_path(&self, extension: &str) -> Result<PathBuf, Stop> {
        let failed = |e| Stop::Failed(format!("the temporary folder {} can't be written: {e}", self.root.display()));
        let mut st = self.state();
        if st.closed {
            return Err(Stop::Canceled);
        }
        let session = match &mut st.session {
            Some(s) if s.dir.is_dir() => s,
            s => s.insert(Session::new(&self.root).map_err(failed)?),
        };
        Ok(session.new_path(extension))
    }

    /// Kills the running converter, if there is one.
    fn stop(&self) {
        let child = self.state().child.take();
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Adobe {
    fn drop(&mut self) {
        self.close();
    }
}

/// `files` split into runs. The converter names its output after the source, so a run has every name
/// only once, in any case.
fn batches<'a>(files: &[&'a Key]) -> Vec<Vec<&'a Key>> {
    let mut out: Vec<(Vec<&Key>, HashSet<String>, usize)> = Vec::new();
    for &f in files {
        let name = f.dng_name().to_string_lossy().to_lowercase();
        let len = f.path.as_os_str().len() + 3;
        match out.iter_mut().find(|(b, names, l)| b.len() < BATCH && l + len <= BATCH_PATHS && !names.contains(&name)) {
            Some((b, names, l)) => {
                b.push(f);
                names.insert(name);
                *l += len;
            }
            None => out.push((vec![f], HashSet::from([name]), len)),
        }
    }
    out.into_iter().map(|b| b.0).collect()
}

/// How a converter process ended.
struct Ended {
    ok: bool,
    /// Its last error message, else its exit status.
    said: String,
}

/// The conversion of some files, a part of a larger one.
struct Run<'a> {
    adobe: &'a Adobe,
    program: &'a Path,
    /// The files of the whole conversion, whose DNGs stay when the disk is full.
    wanted: &'a [Key],
    progress: &'a dyn Progress,
    done: usize,
    total: f32,
}

impl Run<'_> {
    /// Converts `files` in one process. Those it leaves out get a process of their own: the converter
    /// skips the files after one it can't open.
    fn batch(&self, files: &[&Key]) -> Result<(), Stop> {
        let mut left = files.to_vec();
        if files.len() > 1 {
            let dir = self.adobe.new_path("")?;
            let ended = self.start(files, &dir);
            let made = names(&dir);
            // a process that failed can leave partial files under their final names
            if ended.as_ref().is_ok_and(|e| e.ok) && made.iter().all(|n| files.iter().any(|f| f.dng_name() == *n)) {
                left.retain(|f| !made.contains(&f.dng_name()) || !self.take(f, &dir.join(f.dng_name())));
            }
            let _ = fs::remove_dir_all(&dir);
            ended?;
        }
        left.iter().try_for_each(|f| self.single(f))
    }

    fn single(&self, file: &Key) -> Result<(), Stop> {
        loop {
            let dir = self.adobe.new_path("")?;
            let result = self.start(&[file], &dir).map(|ended| {
                let made = names(&dir).into_iter().find(|n| Path::new(n).extension().is_some_and(|e| e == "dng"));
                // a partial DNG doesn't decode, the converter writes its header last
                if made.is_some_and(|n| self.take(file, &dir.join(n))) { Ok(None) } else { room(&dir, file.len).map(|_| Some(ended.said)) }
            });
            let _ = fs::remove_dir_all(&dir);
            match result? {
                Ok(None) => return Ok(()),
                Ok(Some(said)) => {
                    self.adobe.keep(file, Err(format!("Adobe DNG Converter made no DNG: {said}")));
                    return Ok(());
                }
                Err(_) if self.adobe.make_room(self.wanted) => {}
                Err(e) => return Err(Stop::Failed(format!("no space for temporary DNGs in {}: {e}", self.adobe.root.display()))),
            }
        }
    }

    /// Keeps the finished DNG `made` for `file`.
    fn take(&self, file: &Key, made: &Path) -> bool {
        let Ok(path) = self.adobe.new_path(".dng") else { return false };
        if fs::rename(made, &path).is_err() {
            return false;
        }
        let size = fs::metadata(&path).map_or(0, |m| m.len());
        self.adobe.keep(file, Ok(Arc::new(Dng { path, size })));
        true
    }

    /// Runs the converter on `files` into the new folder `dir` and waits for its end.
    fn start(&self, files: &[&Key], dir: &Path) -> Result<Ended, Stop> {
        fs::create_dir(dir).map_err(|e| Stop::Failed(format!("the temporary folder {} can't be written: {e}", self.adobe.root.display())))?;
        let mut command = Command::new(self.program);
        // lossless, without preview
        command.args(["-c", "-p0", "-d"]).arg(dir).args(files.iter().map(|f| &f.path));
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let (tx, said) = mpsc::channel();
        {
            let mut st = self.adobe.state();
            if st.closed {
                return Err(Stop::Canceled);
            }
            let mut child = command.spawn().map_err(|e| Stop::Failed(format!("Adobe DNG Converter didn't start: {e}")))?;
            // read on a thread, a full pipe would stall the converter
            if let Some(mut err) = child.stderr.take() {
                std::thread::spawn(move || {
                    let mut text = Vec::new();
                    let _ = (&mut err).take(1 << 20).read_to_end(&mut text);
                    let _ = tx.send(text);
                    let _ = std::io::copy(&mut err, &mut std::io::sink());
                });
            }
            st.child = Some(child);
        }
        let mut last = (Instant::now(), (0, 0));
        loop {
            // taken by `close` when there is none
            let status = match self.adobe.state().child.as_mut().map(Child::try_wait) {
                Some(Ok(status)) => status,
                None | Some(Err(_)) => return Err(Stop::Canceled),
            };
            if let Some(status) = status {
                self.adobe.state().child = None;
                let text = said.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
                let said = last_error(&String::from_utf8_lossy(&text)).unwrap_or_else(|| status.to_string());
                return Ok(Ended { ok: status.success(), said });
            }
            let now = written(dir);
            if now != last.1 {
                last = (Instant::now(), now);
                self.progress.report(Stage::Convert, ((self.done + now.0) as f32 / self.total).min(1.0));
            }
            if self.progress.is_canceled() {
                self.adobe.stop();
                return Err(Stop::Canceled);
            }
            if last.0.elapsed() > self.adobe.stall {
                self.adobe.stop();
                return Err(Stop::Failed(format!("Adobe DNG Converter was stopped after {} s without output", self.adobe.stall.as_secs())));
            }
            std::thread::sleep(POLL);
        }
    }
}

/// Text of the last `*** Error: ... ***` line.
fn last_error(stderr: &str) -> Option<String> {
    stderr.lines().rev().find_map(|l| l.trim().strip_prefix("*** Error: ")).map(|l| l.trim_end_matches([' ', '*']).to_string())
}

fn names(dir: &Path) -> Vec<OsString> {
    fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default()
}

/// Number and bytes of the files in `dir`.
fn written(dir: &Path) -> (usize, u64) {
    let sizes = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.metadata().map_or(0, |m| m.len()));
    sizes.fold((0, 0), |(n, bytes), size| (n + 1, bytes + size))
}

/// Whether `dir` takes a DNG of a source with `len` bytes, tried with a file of four times its size.
/// The converter's messages don't tell a full disk from a bad file.
fn room(dir: &Path, len: u64) -> std::io::Result<()> {
    let path = dir.join("room");
    let r = File::create(&path).and_then(|mut f| {
        let zeros = vec![0; 1 << 20];
        (0..=(4 * len) >> 20).try_for_each(|_| f.write_all(&zeros))
    });
    let _ = fs::remove_file(&path);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testraw::{self, bayer, converter_runs, high_efficiency};
    use crate::{Decoder, Unsupported, decode};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A folder with the fake converter, removed at the end.
    struct Lab {
        dir: PathBuf,
        adobe: Arc<Adobe>,
        decoder: Decoder,
    }

    impl Lab {
        fn new(name: &str) -> Self {
            Self::with(name, LIMIT, Duration::from_secs(60))
        }

        fn with(name: &str, limit: u64, stall: Duration) -> Self {
            let dir = testraw::temp_dir(&format!("adobe-{name}"));
            let adobe = Arc::new(Adobe::with(Some(testraw::fake_converter(&dir)), dir.join("dngs"), limit, stall));
            Self { dir, decoder: Decoder { adobe: Some(adobe.clone()) }, adobe }
        }

        /// The source `name`, in which every sample is `v`.
        fn source(&self, name: &str, mode: &str, v: u16) -> PathBuf {
            let path = self.dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            high_efficiency(&path, mode, &bayer(32, 24, vec![v; 32 * 24]));
            path
        }

        fn runs(&self) -> Vec<String> {
            converter_runs(&self.dir)
        }

        /// Files below the folder of the DNGs, without the locks.
        fn dngs(&self) -> usize {
            let sessions = fs::read_dir(self.dir.join("dngs")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
            sessions.map(|s| names(&s).iter().filter(|n| *n != "lock").count()).sum()
        }

        fn error(&self, path: &Path) -> String {
            format!("{:#}", self.decoder.decode(path).err().expect("an error"))
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            self.adobe.close();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn first_sample(f: &crate::RawFile) -> u16 {
        crate::decode::pixels_u16(&f.image).unwrap()[0]
    }

    /// Cancels from the `n`th report on.
    struct CancelAfter(AtomicUsize, usize);

    impl Progress for CancelAfter {
        fn report(&self, stage: Stage, fraction: f32) {
            assert!(stage == Stage::Convert && (0.0..=1.0).contains(&fraction));
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn is_canceled(&self) -> bool {
            self.0.load(Ordering::Relaxed) >= self.1
        }
    }

    /// The conversion happens once, next to nothing of it shows, and nothing of it stays.
    #[test]
    fn unsupported_raws_decode_through_the_converter() {
        let lab = Lab::new("convert");
        let p = lab.source("shots \u{e4}\u{df}/DSC_0001.NEF", "convert", 4000);
        let bytes = fs::read(&p).unwrap();
        for _ in 0..3 {
            let f = lab.decoder.decode(&p).unwrap();
            assert_eq!((f.path.as_path(), first_sample(&f), f.image.width), (p.as_path(), 4000, 32));
            assert!(!f.dng_root.is_empty() && f.metadata.exif.modify_date.is_none());
        }
        assert_eq!(lab.runs(), ["DSC_0001.NEF"]);
        assert_eq!((fs::read(&p).unwrap(), names(p.parent().unwrap()).len(), lab.dngs()), (bytes, 1, 1));
        lab.adobe.close();
        assert_eq!(names(&lab.dir.join("dngs")), ["lock"]);
        let before = LOOKUPS.get();
        assert!(lab.error(&p).ends_with("support was turned off") && lab.decoder.prepare(&[p], &()).is_ok());
        assert_eq!((LOOKUPS.get(), lab.runs().len()), (before, 1));
    }

    /// Without the converter turned on it is not looked for, and the error names the file.
    #[test]
    fn nothing_is_looked_up_or_started_while_off() {
        let lab = Lab::new("off");
        let p = lab.source("DSC_0001.NEF", "convert", 4000);
        let before = LOOKUPS.get();
        let off = Decoder::default();
        off.prepare(std::slice::from_ref(&p), &()).unwrap();
        for r in [off.decode(&p), decode(&p)] {
            let e = r.err().unwrap();
            assert!(e.is::<Unsupported>() && e.to_string().contains("DSC_0001.NEF: Nikon's High Efficiency compression isn't supported"), "{e}");
        }
        assert_eq!((LOOKUPS.get(), lab.runs().len(), lab.dngs()), (before, 0, 0));
        assert!(!lab.dir.join("dngs").exists());
    }

    /// Files rawler reads, and files it finds broken, never reach the converter.
    #[test]
    fn only_unsupported_files_reach_the_converter() {
        let lab = Lab::new("others");
        let fine = lab.dir.join("fine.dng");
        testraw::write_dng(&fine, &bayer(32, 24, vec![4000; 32 * 24]));
        let nef = lab.dir.join("fine.NEF");
        fs::copy(&fine, &nef).unwrap();
        let he = fs::read(lab.source("he.NEF", "convert", 4000)).unwrap();
        let broken =
            [("cut.NEF", &he[..he.len() - 1]), ("header.NEF", &he[..40]), ("text.NEF", b"not a raw"), ("empty.NEF", b"")].map(|(n, bytes)| {
                fs::write(lab.dir.join(n), bytes).unwrap();
                lab.dir.join(n)
            });
        let before = LOOKUPS.get();
        for p in [&fine, &nef] {
            lab.decoder.prepare(std::slice::from_ref(p), &()).unwrap();
            assert_eq!(first_sample(&lab.decoder.decode(p).unwrap()), 4000);
        }
        for p in &broken {
            lab.decoder.prepare(std::slice::from_ref(p), &()).unwrap();
            assert!(!lab.error(p).contains("isn't supported"), "{}", lab.error(p));
        }
        assert!(lab.error(&broken[0]).contains("ends before its image data"), "{}", lab.error(&broken[0]));
        assert_eq!((LOOKUPS.get(), lab.runs().len()), (before, 0));
    }

    #[test]
    fn stacks_convert_in_batches() {
        let lab = Lab::new("batch");
        let files: Vec<PathBuf> = (0..40).map(|k| lab.source(&format!("DSC_{k:04}.NEF"), "convert", 1000 + k)).collect();
        let progress = CancelAfter(AtomicUsize::new(0), usize::MAX);
        lab.decoder.prepare(&files, &progress).unwrap();
        lab.decoder.prepare(&files, &progress).unwrap();
        for (k, f) in files.iter().enumerate() {
            assert_eq!(first_sample(&lab.decoder.decode(f).unwrap()), 1000 + k as u16);
        }
        let runs: Vec<usize> = lab.runs().iter().map(|r| r.split(' ').count()).collect();
        assert_eq!((runs, lab.dngs()), (vec![32, 8], 40));
        assert!(progress.0.load(Ordering::Relaxed) > 0);
    }

    /// A file that fails, ends or crashes the converter costs the others of its batch nothing.
    #[test]
    fn one_bad_file_fails_alone() {
        for (mode, why) in [("fail", "Failed to convert 'b.NEF'"), ("refuse", "Invalid source file"), ("crash", "b.NEF: the DNG from")] {
            let lab = Lab::new(mode);
            let files = [("a.NEF", "convert"), ("b.NEF", mode), ("c.NEF", "convert")].map(|(n, m)| lab.source(n, m, 4000));
            lab.decoder.prepare(&files, &()).unwrap();
            assert!(lab.decoder.decode(&files[0]).is_ok() && lab.decoder.decode(&files[2]).is_ok(), "{mode}");
            let e = lab.error(&files[1]);
            assert!(e.contains("b.NEF") && e.contains(why), "{mode}: {e}");
            assert!(!e.contains("dngs"), "{mode}: {e}");
            // the failure is kept until the next stack asks
            let runs = lab.runs().len();
            lab.error(&files[1]);
            assert_eq!(lab.runs().len(), runs, "{mode}");
            lab.source("b.NEF", "convert", 5000);
            assert_eq!(first_sample(&lab.decoder.decode(&files[1]).unwrap()), 5000, "{mode}");
        }
    }

    #[test]
    fn a_broken_dng_is_an_error_of_the_original() {
        let lab = Lab::new("garbage");
        let p = lab.source("DSC_0001.NEF", "garbage", 4000);
        for _ in 0..2 {
            let e = lab.error(&p);
            assert!(e.contains("DSC_0001.NEF: the DNG from Adobe DNG Converter can't be read") && !e.contains("dngs"), "{e}");
        }
        assert_eq!((lab.runs().len(), lab.dngs()), (1, 0));
    }

    /// A converter that hangs is stopped, and only waited for once.
    #[test]
    fn a_hanging_converter_is_stopped() {
        let lab = Lab::with("hang", LIMIT, Duration::from_secs(1));
        let files = [("a.NEF", "convert"), ("b.NEF", "hang")].map(|(n, m)| lab.source(n, m, 4000));
        let t0 = Instant::now();
        lab.decoder.prepare(&files, &()).unwrap();
        assert!(lab.error(&files[1]).contains("without output"), "{}", lab.error(&files[1]));
        assert!(t0.elapsed() < Duration::from_millis(2900));
        std::thread::sleep(Duration::from_millis(3100));
        assert!(!lab.runs().contains(&"woke up".to_string()) && lab.dngs() == 0);
    }

    #[test]
    fn equal_names_keep_their_own_pixels() {
        let lab = Lab::new("names");
        let files = ["one/DSC_1.NEF", "two/DSC_1.NEF", "three/dsc_1.nef", "one/DSC_1.NRW", "one/DSC_2.NEF"];
        let files: Vec<PathBuf> = files.iter().zip(1000..).map(|(n, v)| lab.source(n, "convert", v)).collect();
        lab.decoder.prepare(&files, &()).unwrap();
        for (f, v) in files.iter().zip(1000..) {
            assert_eq!(first_sample(&lab.decoder.decode(f).unwrap()), v);
        }
        assert_eq!(lab.runs().len(), 4);
    }

    #[test]
    fn a_missing_converter_is_an_error() {
        let lab = Lab::new("missing");
        let p = lab.source("DSC_0001.NEF", "convert", 4000);
        let program = lab.adobe.custom.clone().unwrap();
        fs::rename(&program, lab.dir.join("moved")).unwrap();
        lab.decoder.prepare(std::slice::from_ref(&p), &()).unwrap();
        let e = lab.error(&p);
        assert!(e.contains("DSC_0001.NEF: Adobe DNG Converter wasn't found"), "{e}");
        // installed while stackrr runs
        fs::rename(lab.dir.join("moved"), &program).unwrap();
        assert!(lab.decoder.decode(&p).is_ok());
        // a file that isn't a program
        lab.source("DSC_0001.NEF", "convert", 5000);
        fs::remove_file(&program).unwrap();
        fs::write(&program, "text").unwrap();
        assert!(lab.error(&p).contains("didn't start"), "{}", lab.error(&p));
    }

    #[test]
    fn concurrent_requests_convert_once() {
        let lab = Lab::new("concurrent");
        let files = ["a.NEF", "b.NEF"].map(|n| lab.source(n, "slow", 4000));
        std::thread::scope(|s| {
            for k in 0..12 {
                let (decoder, f) = (lab.decoder.clone(), &files[k % 2]);
                s.spawn(move || assert_eq!(first_sample(&decoder.decode(f).unwrap()), 4000));
            }
        });
        let mut runs = lab.runs();
        runs.sort();
        assert_eq!(runs, ["a.NEF", "b.NEF"]);
    }

    /// A cancel ends the converter at once and leaves nothing behind.
    #[test]
    fn canceling_stops_the_converter() {
        let lab = Lab::new("cancel");
        let files = [("a.NEF", "slow"), ("b.NEF", "hang")].map(|(n, m)| lab.source(n, m, 4000));
        let t0 = Instant::now();
        let r = lab.decoder.prepare(&files, &CancelAfter(AtomicUsize::new(0), 1));
        assert!(matches!(r, Err(Error::Canceled)));
        assert!(t0.elapsed() < Duration::from_millis(2900));
        std::thread::sleep(Duration::from_millis(3100));
        assert!(!lab.runs().contains(&"woke up".to_string()) && lab.dngs() == 0);
        assert!(lab.decoder.decode(&files[0]).is_ok());
        // a second conversion waits for its turn and can be canceled there
        std::thread::scope(|s| {
            s.spawn(|| assert!(lab.error(&files[1]).ends_with("support was turned off")));
            std::thread::sleep(Duration::from_millis(500));
            let c = lab.source("c.NEF", "convert", 4000);
            assert!(matches!(lab.adobe.prepare(&[c], &CancelAfter(AtomicUsize::new(1), 1)), Err(Error::Canceled)));
            lab.adobe.close();
        });
    }

    #[test]
    fn changed_files_convert_again() {
        let lab = Lab::new("changed");
        let p = lab.source("DSC_0001.NEF", "convert", 4000);
        assert_eq!(first_sample(&lab.decoder.decode(&p).unwrap()), 4000);
        let time = fs::metadata(&p).unwrap().modified().unwrap();
        // same size and time
        lab.source("DSC_0001.NEF", "convert", 5000);
        File::options().write(true).open(&p).unwrap().set_modified(time).unwrap();
        assert_eq!(first_sample(&lab.decoder.decode(&p).unwrap()), 5000);
        assert_eq!((lab.runs().len(), lab.dngs()), (2, 1));
    }

    /// The least recently used DNGs go when they take too much space, and come back when needed.
    #[test]
    fn disk_use_is_bounded() {
        let probe = Lab::new("size");
        let files = [("a.NEF", 1000), ("b.NEF", 2000), ("c.NEF", 3000)];
        probe.decoder.decode(&probe.source("a.NEF", "convert", 1000)).unwrap();
        let size = probe.adobe.state().made.values().flat_map(|m| &m.dng).map(|d| d.size).max().unwrap();
        let lab = Lab::with("limit", size * 5 / 2, Duration::from_secs(60));
        let files = files.map(|(n, v)| lab.source(n, "convert", v));
        lab.decoder.prepare(&files[..2], &()).unwrap();
        lab.decoder.decode(&files[0]).unwrap();
        lab.decoder.decode(&files[2]).unwrap();
        assert_eq!((lab.runs().len(), lab.dngs()), (2, 2));
        lab.decoder.decode(&files[0]).unwrap();
        assert_eq!(lab.runs().len(), 2);
        assert_eq!(first_sample(&lab.decoder.decode(&files[1]).unwrap()), 2000);
        assert_eq!((lab.runs().len(), lab.dngs()), (3, 2));
        // a DNG in use stays until its user is done
        let used = lab.adobe.dng(&files[1]).unwrap();
        lab.adobe.make_room(&[]);
        assert!(used.path.exists() && lab.dngs() == 1);
        drop(used);
        assert_eq!(lab.dngs(), 0);
        // deleted by the system
        let used = lab.adobe.dng(&files[1]).unwrap();
        fs::remove_file(&used.path).unwrap();
        assert!(lab.decoder.decode(&files[1]).is_ok());
    }

    /// Folders of processes that are gone are removed, those in use stay.
    #[test]
    fn folders_left_by_a_crash_are_removed() {
        let lab = Lab::new("left");
        let p = lab.source("DSC_0001.NEF", "convert", 4000);
        lab.decoder.decode(&p).unwrap();
        let root = lab.dir.join("dngs");
        let leave = || {
            for n in ["1-0", "2-0"] {
                fs::create_dir_all(root.join(n)).unwrap();
                fs::write(root.join(n).join("1.dng"), "left").unwrap();
            }
            fs::write(root.join("1-0").join("lock"), "").unwrap();
        };
        leave();
        // at the start of another stackrr, and when it converts
        let other = Decoder { adobe: Some(Arc::new(Adobe::with(lab.adobe.custom.clone(), root.clone(), LIMIT, STALL))) };
        assert_eq!((names(&root).len(), lab.dngs()), (2, 1));
        leave();
        other.decode(&p).unwrap();
        assert_eq!((names(&root).len(), lab.dngs()), (3, 2));
        drop(other);
        assert_eq!((names(&root).len(), lab.dngs()), (2, 1));
    }

    #[test]
    fn an_unusable_temporary_folder_is_an_error() {
        let lab = Lab::new("folder");
        let p = lab.source("DSC_0001.NEF", "convert", 4000);
        fs::write(lab.dir.join("dngs"), "a file").unwrap();
        assert!(lab.error(&p).contains("can't be written"), "{}", lab.error(&p));
        assert_eq!(lab.runs().len(), 0);
    }

    #[test]
    fn the_last_error_line_is_reported() {
        let text = "*** GPU Warning: GPU3 disabled. ***\n*** Error: Failed to convert 'a.NEF' ***\nInvalid\n";
        assert_eq!(last_error(text).as_deref(), Some("Failed to convert 'a.NEF'"));
        assert_eq!(last_error("*** GPU Warning ***\n"), None);
    }
}
