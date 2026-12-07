use crate::align::Rect;
use crate::error::Result;
use crate::focus::{detection_scale, grey, grey_reduced};
use crate::image::{Image, Plane16};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

/// A decoded source frame.
#[derive(Clone, Debug)]
pub struct Frame {
    /// Colour in `[0, 1]`, or the four CFA planes of a raw frame.
    pub image: Image,
    /// Bit depth of the source file (8, 16, or 32 for float).
    pub bits: u8,
    /// Precomputed grey image for alignment and the focus measure, with its scale relative to
    /// `image`. Without it the grey image is derived from `image` at half size.
    pub detect: Option<(Plane16, f32)>,
    /// Sample phase per channel in pixels, for channels on shifted lattices (CFA planes).
    pub phases: Option<Vec<[f32; 2]>>,
    pub encoding: Encoding,
}

impl Frame {
    pub fn new(image: Image, bits: u8) -> Self {
        Self { image, bits, detect: None, phases: None, encoding: Encoding::Plain }
    }
}

/// How sample values relate to linear light; decides how a brightness factor is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    /// The factor multiplies the stored values.
    Plain,
    /// `z = ((x + p)/(1 + p))^(1/γ)` with linear `x`; a factor `b` measured on gamma-encoded grey
    /// becomes `x * b^γ` in linear light.
    PedestalGamma { pedestal: f32, gamma: f32 },
}

impl Encoding {
    #[inline]
    pub fn apply_gain(&self, z: f32, b: f32) -> f32 {
        match *self {
            Encoding::Plain => z * b,
            Encoding::PedestalGamma { pedestal: p, gamma: g } => {
                let x = z.max(0.0).powf(g) * (1.0 + p) - p;
                (((x * b.powf(g)) + p) / (1.0 + p)).max(0.0).powf(1.0 / g)
            }
        }
    }

    /// Multiplies image samples by the brightness factor `b`, like [`Encoding::apply_gain`].
    pub fn apply_gain_all(&self, data: &mut [f32], b: f32) {
        use rayon::prelude::*;
        match *self {
            Encoding::Plain => data.par_iter_mut().for_each(|v| *v *= b),
            Encoding::PedestalGamma { pedestal: p, gamma: g } => {
                // Tabulated where the result stays clear of the clip at 0.
                let bg = b.powf(g);
                let c = p * (1.0 - bg) / (1.0 + p);
                let lo = ((0.02 - c) / bg).max(0.0).powf(1.0 / g);
                let gain = Tabulated::new(|z| self.apply_gain(z, b), lo, 1.25, 1 << 16);
                data.par_iter_mut().for_each(|v| *v = gain.get(*v));
            }
        }
    }
}

/// A smooth function tabulated on `[lo, hi]` and interpolated linearly, evaluated exactly
/// outside. With 65536 entries the interpolation error stays near 1e-8 for gamma curves away from
/// 0, far below 16-bit steps, at a fraction of the cost of `powf`.
pub struct Tabulated<F> {
    f: F,
    lo: f32,
    inv_step: f32,
    last: f32,
    table: Vec<f32>,
}

impl<F: Fn(f32) -> f32> Tabulated<F> {
    pub fn new(f: F, lo: f32, hi: f32, n: usize) -> Self {
        let step = (hi as f64 - lo as f64) / (n - 1) as f64;
        let table = (0..n).map(|i| f((lo as f64 + i as f64 * step) as f32)).collect();
        Self { f, lo, inv_step: (1.0 / step) as f32, last: (n - 1) as f32, table }
    }

    #[inline]
    pub fn get(&self, x: f32) -> f32 {
        let t = (x - self.lo) * self.inv_step;
        if t >= 0.0 && t < self.last {
            let i = t as usize;
            let (a, b) = (self.table[i], self.table[i + 1]);
            a + (b - a) * (t - i as f32)
        } else {
            (self.f)(x)
        }
    }
}

/// What the analysis pass of the depth-map methods needs from a frame.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub w: usize,
    pub h: usize,
    /// Channels of the frame's image.
    pub c: usize,
    /// Grey image for alignment and the focus measure, and its scale relative to the frame.
    pub grey: Plane16,
    pub scale: f32,
}

impl Analysis {
    pub fn of(mut frame: Frame) -> Self {
        let (grey, scale) = detection(&mut frame);
        Self { w: frame.image.w, h: frame.image.h, c: frame.image.c, grey, scale }
    }
}

/// The frame's grey detection image and its scale: `detect` if the source made one, else derived
/// from the image at half size.
pub fn detection(frame: &mut Frame) -> (Plane16, f32) {
    frame.detect.take().unwrap_or_else(|| (grey_reduced(&grey(&frame.image, frame.bits)), detection_scale(frame.image.w)))
}

/// A frame request: the whole frame or only its analysis data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Request {
    Full(usize),
    Analysis(usize),
}

/// Random-access frame provider. Depth-map methods read every frame twice.
pub trait FrameSource: Sync {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn load(&self, index: usize) -> Result<Frame>;

    /// Only the analysis data of a frame. Sources that make the grey image cheaper than the whole
    /// frame override this.
    fn load_analysis(&self, index: usize) -> Result<Analysis> {
        self.load(index).map(Analysis::of)
    }

    /// The order in which frames will be requested, for sources that load ahead.
    fn plan(&self, _order: &[Request]) {}

    /// The part of every frame that holds picture, in frame pixels, when it is smaller than the
    /// frame: raws with a masked sensor border. The merge treats the rest as outside the frame, so
    /// the source fills it from the area's edge.
    fn area(&self) -> Option<Rect> {
        None
    }
}

/// Loads the frames that follow a request on background threads: the next ones of the plan, or
/// without one in the direction of the last two requests.
pub struct Prefetch<S> {
    src: Arc<S>,
    ahead: usize,
    state: Mutex<PrefetchState>,
}

enum Loaded {
    Full(Frame),
    Analysis(Analysis),
}

#[derive(Default)]
struct PrefetchState {
    last: Option<usize>,
    pending: HashMap<Request, Receiver<Result<Loaded>>>,
    plan: Vec<Request>,
    /// Position in `plan` after the last request.
    cursor: usize,
}

impl<S: FrameSource + Send + 'static> Prefetch<S> {
    pub fn new(src: S, ahead: usize) -> Self {
        Self { src: Arc::new(src), ahead, state: Mutex::default() }
    }

    pub fn inner(&self) -> &S {
        &self.src
    }

    fn fetch(&self, st: &mut PrefetchState, requests: &[Request]) {
        for &r in requests {
            if let Entry::Vacant(e) = st.pending.entry(r) {
                let (tx, rx) = channel();
                let src = self.src.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(match r {
                        Request::Full(i) => src.load(i).map(Loaded::Full),
                        Request::Analysis(i) => src.load_analysis(i).map(Loaded::Analysis),
                    });
                });
                e.insert(rx);
            }
        }
    }

    /// The prefetched result of `r`, if it was requested ahead, and the next requests started.
    fn take(&self, r: Request) -> Option<Result<Loaded>> {
        let ready = {
            let mut st = self.state.lock().unwrap();
            let ready = st.pending.remove(&r);
            let next: Vec<Request> = match st.plan[st.cursor.min(st.plan.len())..].iter().position(|&q| q == r) {
                Some(p) => {
                    st.cursor += p + 1;
                    st.plan[st.cursor..].iter().take(self.ahead).copied().collect()
                }
                None => match r {
                    Request::Full(index) => {
                        let forward = st.last.is_none_or(|l| index >= l);
                        st.last = Some(index);
                        (1..=self.ahead)
                            .map_while(|i| if forward { index.checked_add(i) } else { index.checked_sub(i) })
                            .filter(|&j| j < self.src.len())
                            .map(Request::Full)
                            .collect()
                    }
                    Request::Analysis(_) => Vec::new(),
                },
            };
            self.fetch(&mut st, &next);
            ready
        };
        ready.and_then(|rx| rx.recv().ok())
    }
}

impl<S: FrameSource + Send + 'static> FrameSource for Prefetch<S> {
    fn len(&self) -> usize {
        self.src.len()
    }

    fn area(&self) -> Option<Rect> {
        self.src.area()
    }

    fn plan(&self, order: &[Request]) {
        let mut st = self.state.lock().unwrap();
        st.plan = order.to_vec();
        st.cursor = 0;
        let first: Vec<Request> = order.iter().take(self.ahead).copied().collect();
        self.fetch(&mut st, &first);
    }

    fn load(&self, index: usize) -> Result<Frame> {
        match self.take(Request::Full(index)) {
            Some(Ok(Loaded::Full(f))) => Ok(f),
            Some(Err(e)) => Err(e),
            _ => self.src.load(index),
        }
    }

    fn load_analysis(&self, index: usize) -> Result<Analysis> {
        match self.take(Request::Analysis(index)) {
            Some(Ok(Loaded::Analysis(a))) => Ok(a),
            Some(Err(e)) => Err(e),
            _ => self.src.load_analysis(index),
        }
    }
}

pub struct MemSource(pub Vec<Frame>);

impl FrameSource for MemSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> Result<Frame> {
        Ok(self.0[index].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabulated_gain_matches_the_formula() {
        let e = Encoding::PedestalGamma { pedestal: 0.085, gamma: 2.2 };
        for b in [0.93f32, 0.99, 1.0001, 1.04, 1.12] {
            let zs: Vec<f32> = (0..200_000).map(|i| -0.05 + i as f32 * 1.4 / 200_000.0).collect();
            let mut t = zs.clone();
            e.apply_gain_all(&mut t, b);
            let worst = zs.iter().zip(&t).map(|(&z, &v)| (e.apply_gain(z, b) - v).abs()).fold(0.0, f32::max);
            assert!(worst < 5e-7, "b {b}: {worst}");
        }
    }

    #[test]
    fn prefetch_returns_the_requested_frames_in_both_directions() {
        let frames = (0..6).map(|k| Frame::new(Image { w: 1, h: 1, c: 3, data: vec![k as f32; 3] }, 8)).collect();
        let p = Prefetch::new(MemSource(frames), 2);
        for k in (0..6).chain((0..6).rev()) {
            assert_eq!(p.load(k).unwrap().image.data[0], k as f32);
        }
    }

    #[test]
    fn pedestal_gain_matches_linear_gain() {
        let e = Encoding::PedestalGamma { pedestal: 0.05, gamma: 2.2 };
        let x: f32 = 0.3;
        let z = ((x + 0.05) / 1.05).powf(1.0 / 2.2);
        let z2 = e.apply_gain(z, 1.1);
        let x2 = z2.powf(2.2) * 1.05 - 0.05;
        assert!((x2 - x * 1.1f32.powf(2.2)).abs() < 1e-5);
    }
}
