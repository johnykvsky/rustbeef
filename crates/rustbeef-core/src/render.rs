//! The end of the pipeline that runs in the sound card's callback: takes frames out of the
//! ring buffer, applies volume, and fades so that pause and seek do not click.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};

use rtrb::Consumer;

/// What the engine and the callback tell each other. Frame numbers count everything that was
/// ever put into the ring buffer.
#[derive(Default)]
pub struct Shared {
    pub playing: AtomicBool,
    /// Linear gain, as `f32` bits.
    pub gain: AtomicU32,
    /// Frames taken out of the ring buffer.
    pub consumed: AtomicU64,
    /// Goes up when everything before `flush_to` should be thrown away.
    pub flushes: AtomicU32,
    pub flush_to: AtomicU64,
    /// Fade in after the flush. Not wanted at the start of a track.
    pub flush_fade_in: AtomicBool,
}

impl Shared {
    pub fn flush(&self, to: u64, fade_in: bool) {
        self.flush_to.store(to, Relaxed);
        self.flush_fade_in.store(fade_in, Relaxed);
        self.flushes.fetch_add(1, Release);
    }

    /// The first frame that has not been heard yet and will be.
    pub fn heard(&self) -> u64 {
        self.consumed.load(Acquire).max(self.flush_to.load(Relaxed))
    }
}

pub struct Renderer {
    shared: Arc<Shared>,
    ring: Consumer<f32>,
    flushes_done: u32,
    /// 0 to 1, for fading.
    envelope: f32,
    /// Begin the next sound at full level instead of fading in.
    hard_start: bool,
    gain: f32,
    step: f32,
}

/// Only the callback locks it while the output is open, and only the engine while it is not.
pub type SharedRenderer = Arc<Mutex<Renderer>>;

const FADE_SECONDS: f32 = 0.008;

impl Renderer {
    pub fn new(shared: Arc<Shared>, ring: Consumer<f32>) -> Self {
        let gain = f32::from_bits(shared.gain.load(Relaxed));
        Self {
            shared,
            ring,
            flushes_done: 0,
            envelope: 0.0,
            hard_start: true,
            gain,
            step: 1.0,
        }
    }

    /// When the output is opened. Nothing is heard yet, so there is nothing to fade from.
    pub fn set_rate(&mut self, rate: u32) {
        self.gain = f32::from_bits(self.shared.gain.load(Relaxed));
        self.step = 1.0 / (rate as f32 * FADE_SECONDS);
    }

    /// Fills `out` with interleaved stereo.
    pub fn render(&mut self, out: &mut [f32]) {
        let playing = self.shared.playing.load(Acquire);
        let gain = f32::from_bits(self.shared.gain.load(Relaxed));
        let mut flush = self.shared.flushes.load(Acquire) != self.flushes_done;
        let mut consumed = self.shared.consumed.load(Relaxed);

        for frame in out.as_chunks_mut::<2>().0 {
            if flush && (self.envelope == 0.0 || self.ring.slots() < 2) {
                consumed = self.skip(consumed);
                flush = false;
            }
            let on = playing && !flush;
            if !on && self.envelope == 0.0 {
                frame.fill(0.0);
                continue;
            }
            if std::mem::take(&mut self.hard_start) {
                self.envelope = 1.0;
            }
            let target = if on { 1.0 } else { 0.0 };
            self.envelope += (target - self.envelope).clamp(-self.step, self.step);
            self.gain += (gain - self.gain).clamp(-self.step, self.step);
            match (self.ring.slots() >= 2).then(|| (self.ring.pop(), self.ring.pop())) {
                Some((Ok(left), Ok(right))) => {
                    frame[0] = left * self.envelope * self.gain;
                    frame[1] = right * self.envelope * self.gain;
                    consumed += 1;
                }
                _ => frame.fill(0.0),
            }
        }
        self.shared.consumed.store(consumed, Release);
    }

    /// Frames ready to be rendered.
    #[cfg(test)]
    pub fn buffered(&self) -> usize {
        let stale = self.shared.heard() - self.shared.consumed.load(Relaxed);
        (self.ring.slots() / 2).saturating_sub(stale as usize)
    }

    /// Does what the callback would do about a flush. For when the output is closed.
    pub fn flush_now(&mut self) {
        if self.shared.flushes.load(Acquire) != self.flushes_done {
            let consumed = self.skip(self.shared.consumed.load(Relaxed));
            self.shared.consumed.store(consumed, Release);
        }
    }

    fn skip(&mut self, consumed: u64) -> u64 {
        self.flushes_done = self.shared.flushes.load(Acquire);
        let to = self.shared.flush_to.load(Relaxed);
        let samples = (to.saturating_sub(consumed) as usize * 2).min(self.ring.slots());
        if let Ok(chunk) = self.ring.read_chunk(samples) {
            chunk.commit_all();
        }
        self.envelope = 0.0;
        self.hard_start = !self.shared.flush_fade_in.load(Relaxed);
        consumed.max(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(frames: usize) -> (Arc<Shared>, rtrb::Producer<f32>, Renderer) {
        let shared = Arc::new(Shared::default());
        shared.gain.store(1f32.to_bits(), Relaxed);
        let (mut producer, consumer) = rtrb::RingBuffer::new(100_000);
        producer.push_entire_slice(&vec![0.5; frames * 2]).unwrap();
        let mut renderer = Renderer::new(shared.clone(), consumer);
        renderer.set_rate(48_000);
        (shared, producer, renderer)
    }

    fn biggest_step(out: &[f32]) -> f32 {
        out.as_chunks::<2>()
            .0
            .iter()
            .zip(out.as_chunks::<2>().0.iter().skip(1))
            .map(|(a, b)| (a[0] - b[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_track_starts_at_full_level() {
        let (shared, _producer, mut renderer) = setup(1000);
        shared.flush(0, false);
        shared.playing.store(true, Relaxed);
        let mut out = [0.0; 200];
        renderer.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.5));
        assert_eq!(shared.heard(), 100);
    }

    #[test]
    fn pause_and_resume_fade_and_lose_nothing() {
        let (shared, _producer, mut renderer) = setup(20_000);
        shared.flush(0, false);
        shared.playing.store(true, Relaxed);
        let mut out = vec![0.0; 2000];
        renderer.render(&mut out[..1000]);
        shared.playing.store(false, Relaxed);
        renderer.render(&mut out[1000..]);
        assert!(biggest_step(&out) < 0.01);
        assert_eq!(out[1999], 0.0);
        let paused_at = shared.heard();
        renderer.render(&mut out);
        assert_eq!(shared.heard(), paused_at);
        shared.playing.store(true, Relaxed);
        renderer.render(&mut out);
        assert!(biggest_step(&out) < 0.01);
        assert_eq!(shared.heard(), paused_at + 1000);
    }

    #[test]
    fn a_track_loaded_paused_is_silent() {
        let (shared, _producer, mut renderer) = setup(1000);
        shared.flush(0, false);
        renderer.flush_now();
        let mut out = [1.0; 200];
        renderer.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(shared.heard(), 0);
    }

    #[test]
    fn a_seek_drops_the_old_frames_without_a_click() {
        let (shared, mut producer, mut renderer) = setup(5000);
        shared.flush(0, false);
        shared.playing.store(true, Relaxed);
        let mut out = vec![0.0; 4000];
        renderer.render(&mut out[..1000]);
        shared.flush(5000, true);
        producer.push_entire_slice(&vec![-0.5; 10_000]).unwrap();
        renderer.render(&mut out[1000..]);
        assert!(biggest_step(&out) < 0.01);
        assert_eq!(out[3999], -0.5);
        assert!(shared.heard() > 5000);
    }

    #[test]
    fn an_empty_buffer_is_silence_and_does_not_count() {
        let (shared, _producer, mut renderer) = setup(10);
        shared.flush(0, false);
        shared.playing.store(true, Relaxed);
        let mut out = [1.0; 100];
        renderer.render(&mut out);
        assert!(out[20..].iter().all(|&s| s == 0.0));
        assert_eq!(shared.heard(), 10);
    }
}
