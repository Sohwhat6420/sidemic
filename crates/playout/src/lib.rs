//! The phone mic's playout buffer on the PC: audio arrives from the phone in Wi-Fi-sized lumps and leaves for
//! VB-CABLE in 5 ms pulls. This crate decides how much to keep queued and how the queue is brought back to that
//! size, with no I/O, so it can be tested anywhere against recorded arrival logs.
//!
//! Two parts:
//! - [`Jitter`] sizes the queue to keep: 40 ms, plus how late the link has been in the last 5 s.
//! - [`Playout`] holds the samples and plays them out. It refills to the target after running dry (one short gap
//!   instead of a gap between every burst), and it steers the queue's low point towards a set point:
//!   - **trim**: it reads up to 0.5 % faster or slower than real time, by resampling (Catmull-Rom), so the
//!     phone's and the PC's clocks can't drift the delay up or empty the queue. Up to 2 % while the excess is big;
//!   - **catch-up in pauses**: when the queue is well above the set point (the screen came back on, the Wi-Fi
//!     recovered from a stall), it drops whole 2 ms blocks that are near-silent, the gaps between words, so the
//!     extra delay goes in seconds without touching speech.
//!
//! Before v0.2 the desktop skipped one sample in 200 while the queue held more than twice the target. That clicks
//! on every skip, never slows down (so a phone whose clock runs slow empties the queue and gaps), and leaves a queue
//! anywhere between one and two targets alone, so the delay settled wherever the last burst left it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The sample rate of the phone's mic stream and of the cable.
pub const RATE: u32 = 48_000;
/// Samples per millisecond.
pub const PER_MS: usize = (RATE / 1000) as usize;
/// The least the jitter sizing keeps queued: 40 ms.
pub const TARGET: usize = PER_MS * 40;
/// The most it keeps, however late the Wi-Fi: 300 ms.
pub const MAX_TARGET: usize = PER_MS * 300;

/// How much to keep queued so late audio never empties the cable: 40 ms, plus how late the link has been in the
/// last 5 s.
///
/// Lateness, not the gap between arrivals, is what drains the queue. Some phones batch Wi-Fi traffic while the
/// screen is off (a POCO X6 Pro on HyperOS delivered its mic in ~190 ms bursts, measured 17 Oct 2026), but each
/// burst carries the audio for its whole gap, so steady bursts need no extra queue; only a burst that comes later
/// than the others does. So: just before each arrival, note audio received minus time elapsed (where the queue
/// bottoms out), and keep the spread of those low points over the last 5 s on top of the 40 ms.
#[derive(Default)]
pub struct Jitter {
    start: Option<Instant>,
    received: i64,
    lows: VecDeque<(Instant, i64)>,
}

impl Jitter {
    /// Records `samples` arriving at `now`; returns the queue to keep, in samples.
    pub fn arrived(&mut self, now: Instant, samples: usize) -> usize {
        let start = *self.start.get_or_insert(now);
        let elapsed = ((now - start).as_micros() as i64 * RATE as i64) / 1_000_000;
        self.lows.push_back((now, self.received - elapsed));
        self.received += samples as i64;
        while self.lows.front().is_some_and(|(t, _)| now - *t > Duration::from_secs(5)) {
            self.lows.pop_front();
        }
        let hi = self.lows.iter().map(|(_, x)| *x).max().unwrap_or(0);
        let lo = self.lows.iter().map(|(_, x)| *x).min().unwrap_or(0);
        (TARGET + (hi - lo) as usize).min(MAX_TARGET)
    }
}

/// How [`Playout`] steers its queue. [`Config::default`] is what the desktop uses.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Where the queue's lowest point over `window` is steered to, in samples: the safety margin left when the
    /// latest audio of the window arrives.
    pub floor: usize,
    /// How far back the low point is looked for, in samples of output.
    pub window: usize,
    /// How long, in samples, the trim aims to take to close the gap to `floor` (a proportional controller).
    pub settle: usize,
    /// The most the read speed may differ from real time while the excess is small (0.005 = 0.5 %).
    pub trim: f64,
    /// The most it may differ while the excess is above `big` (catching up after the screen comes back on).
    pub trim_big: f64,
    /// An excess (low point above `floor`) this large, in samples, counts as big, and allows catch-up in pauses.
    pub big: usize,
    /// A 2 ms block whose every sample is below this (linear, 1.0 = full scale) counts as a pause and may be
    /// dropped while the excess is big. 0.0 turns catch-up in pauses off.
    pub quiet: f32,
    /// Below this error (samples), the trim stays at exactly real time.
    pub deadband: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            floor: PER_MS * 20,
            window: RATE as usize * 3,
            settle: RATE as usize * 2,
            trim: 0.005,
            trim_big: 0.02,
            big: PER_MS * 20,
            // About -50 dBFS: the gaps between words after the phone's noise removal.
            quiet: 0.003,
            deadband: PER_MS * 2,
        }
    }
}

/// One block that catch-up in pauses looks at, and drops whole: 2 ms.
const PAUSE_BLOCK: usize = PER_MS * 2;

/// The queue between the phone's socket and the cable. See the crate docs.
pub struct Playout {
    cfg: Config,
    q: VecDeque<f32>,
    /// Refilling to the target before playing again (at the start, and after running dry).
    buffering: bool,
    /// Where between `q[0]` and `q[1]` the next output sample is read, 0.0..1.0.
    frac: f64,
    /// Output samples played so far: the clock the low-point window runs on.
    clock: u64,
    /// Input consumed beyond real time (trim and dropped pauses), in samples. Low points are stored with this
    /// added, so the queue the trim has already removed doesn't keep counting as excess for a whole window.
    extra: f64,
    /// (clock, queue length + extra) after each pull, for the window's low point; kept as a monotonic deque.
    lows: VecDeque<(u64, f64)>,
    /// The clock when the window's history started (at the last refill or jump).
    since: u64,
    /// The last sample played, the left neighbour for the interpolation.
    prev: f32,
    /// The read speed the last pull used (1.0 = real time).
    ratio: f64,
    /// Samples dropped as pauses, in total (for the log).
    pub dropped: u64,
}

impl Default for Playout {
    fn default() -> Self {
        Playout::new(Config::default())
    }
}

impl Playout {
    pub fn new(cfg: Config) -> Playout {
        Playout {
            cfg,
            q: VecDeque::with_capacity(RATE as usize),
            buffering: true,
            frac: 0.0,
            clock: 0,
            extra: 0.0,
            lows: VecDeque::new(),
            since: 0,
            prev: 0.0,
            ratio: 1.0,
            dropped: 0,
        }
    }

    /// Samples queued.
    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    /// The read speed the last pull used: above 1.0 the queue is being drawn down.
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Adds audio from the phone.
    pub fn push(&mut self, samples: &[f32]) {
        self.q.extend(samples);
    }

    /// Throws away all but the newest `keep` samples: after a stall the link delivers a backlog at once, and
    /// playing it through would only add delay.
    pub fn jump_to(&mut self, keep: usize) {
        if self.q.len() > keep {
            let drop = self.q.len() - keep;
            self.q.drain(..drop);
            self.frac = 0.0;
            self.restart_window();
        }
    }

    fn restart_window(&mut self) {
        self.lows.clear();
        self.extra = 0.0;
        self.since = self.clock;
    }

    /// The lowest queue over the window, with what the trim already removed taken off.
    fn low_point(&self) -> Option<f64> {
        // Too little history to say where the low point is: leave the speed alone.
        if self.clock - self.since < (self.cfg.window / 3) as u64 {
            return None;
        }
        Some(self.lows.front()?.1 - self.extra)
    }

    /// Takes up to `n` samples into `out`, keeping `target` queued (from [`Jitter`]) when refilling.
    pub fn take(&mut self, target: usize, n: usize, out: &mut Vec<f32>) {
        if n == 0 {
            return;
        }
        if self.q.len() < 2 {
            // Ran dry: refill to the target before playing again. The window starts over, as the refill sets a
            // new level.
            self.buffering = true;
        }
        if self.buffering {
            if self.q.len() < target.max(4) {
                return;
            }
            self.buffering = false;
            self.restart_window();
        }

        let excess = self.low_point().map(|lp| lp - self.cfg.floor as f64);
        self.ratio = match excess {
            None => 1.0,
            Some(e) if e.abs() < self.cfg.deadband as f64 => 1.0,
            Some(e) => {
                let cap = if e > self.cfg.big as f64 { self.cfg.trim_big } else { self.cfg.trim };
                1.0 + (e / self.cfg.settle as f64).clamp(-cap, cap)
            }
        };

        // Catch-up in pauses: while the excess is big, drop whole near-silent blocks at the front, no more than
        // the excess allows.
        if let Some(e) = excess {
            if self.cfg.quiet > 0.0 && e > self.cfg.big as f64 {
                let mut allow = (e - self.cfg.floor as f64 / 2.0).max(0.0) as usize;
                while allow >= PAUSE_BLOCK
                    && self.q.len() > PAUSE_BLOCK + n
                    && self.q.iter().take(PAUSE_BLOCK).all(|s| s.abs() < self.cfg.quiet)
                {
                    self.q.drain(..PAUSE_BLOCK);
                    self.extra += PAUSE_BLOCK as f64;
                    self.dropped += PAUSE_BLOCK as u64;
                    allow -= PAUSE_BLOCK;
                }
            }
        }

        // Input position before the pull (queue length less the part of q[0] already passed), to count what the
        // pull consumed beyond real time.
        let before = self.q.len() as f64 - self.frac;
        let mut made = 0;
        if self.ratio == 1.0 && self.frac == 0.0 {
            // Real time and on a sample: a plain copy, bit for bit.
            let k = n.min(self.q.len());
            if k > 0 {
                out.extend(self.q.drain(..k));
                self.prev = *out.last().unwrap();
            }
            made = k;
        } else {
            // Catmull-Rom between q[0] and q[1], with the last played sample and q[2] as the neighbours.
            while made < n && self.q.len() >= 2 {
                let p3 = self.q.get(2).copied().unwrap_or(self.q[1]);
                out.push(catmull(self.prev, self.q[0], self.q[1], p3, self.frac as f32));
                made += 1;
                self.frac += self.ratio;
                while self.frac >= 1.0 && !self.q.is_empty() {
                    self.prev = self.q.pop_front().unwrap();
                    self.frac -= 1.0;
                }
            }
        }
        let after = self.q.len() as f64 - self.frac;
        self.extra += (before - after) - made as f64;
        self.clock += made as u64;
        self.note_low();
    }

    fn note_low(&mut self) {
        let level = self.q.len() as f64 + self.extra;
        while self.lows.back().is_some_and(|(_, v)| *v >= level) {
            self.lows.pop_back();
        }
        self.lows.push_back((self.clock, level));
        let window = self.cfg.window as u64;
        while self.lows.front().is_some_and(|(t, _)| self.clock - *t > window) {
            self.lows.pop_front();
        }
    }
}

/// Catmull-Rom interpolation between `p1` (t = 0) and `p2` (t = 1).
fn catmull(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
    let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
    let c = -0.5 * p0 + 0.5 * p2;
    ((a * t + b) * t + c) * t + p1
}
