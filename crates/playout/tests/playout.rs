//! The playout buffer against recorded and synthetic links. Each test pulls 5 ms every 5 ms, as the desktop's
//! cable loop does, and compares with the pre-v0.2 playout (kept below as `Legacy`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tpl_playout::{Config, Jitter, Playout, MAX_TARGET, PER_MS, RATE, TARGET};

/// The playout before v0.2: refill to the target after running dry, and skip one sample in 200 while more than
/// twice the target is queued.
#[derive(Default)]
struct Legacy {
    q: VecDeque<f32>,
    buffering: bool,
}

impl Legacy {
    fn take(&mut self, target: usize, n: usize, out: &mut Vec<f32>) {
        if self.q.is_empty() && n > 0 {
            self.buffering = true;
        }
        if self.buffering {
            if self.q.len() < target {
                return;
            }
            self.buffering = false;
        }
        let fast = self.q.len() > target * 2;
        let mut i = 0;
        let end = out.len() + n;
        while out.len() < end {
            let Some(s) = self.q.pop_front() else { break };
            i += 1;
            if fast && i % 200 == 0 {
                continue;
            }
            out.push(s);
        }
    }
}

trait Queue {
    fn push(&mut self, s: &[f32]);
    fn take(&mut self, target: usize, n: usize, out: &mut Vec<f32>);
    fn len(&self) -> usize;
}

impl Queue for Legacy {
    fn push(&mut self, s: &[f32]) {
        self.q.extend(s);
    }
    fn take(&mut self, target: usize, n: usize, out: &mut Vec<f32>) {
        Legacy::take(self, target, n, out)
    }
    fn len(&self) -> usize {
        self.q.len()
    }
}

impl Queue for Playout {
    fn push(&mut self, s: &[f32]) {
        Playout::push(self, s)
    }
    fn take(&mut self, target: usize, n: usize, out: &mut Vec<f32>) {
        Playout::take(self, target, n, out)
    }
    fn len(&self) -> usize {
        Playout::len(self)
    }
}

/// What a run measured, after its first second.
#[derive(Debug)]
struct Run {
    /// Audio that wasn't there when the cable wanted it, in ms.
    short_ms: usize,
    /// Median and 95th percentile of the queue, in ms.
    median_ms: f64,
    p95_ms: f64,
    /// Mean queue over the last quarter of the run, in ms: where it settled.
    settled_ms: f64,
}

fn summarise(short: usize, mut queue: Vec<usize>) -> Run {
    let tail = &queue[queue.len() * 3 / 4..];
    let settled_ms = tail.iter().sum::<usize>() as f64 / tail.len() as f64 / PER_MS as f64;
    queue.sort_unstable();
    let pick = |p: f64| queue[((queue.len() - 1) as f64 * p) as usize] as f64 / PER_MS as f64;
    Run { short_ms: short / PER_MS, median_ms: pick(0.5), p95_ms: pick(0.95), settled_ms }
}

/// Replays arrivals ("ms since start, samples") through `queue`, pulling 5 ms every 5 ms for `end_ms`.
fn replay(arrivals: &[(f64, usize)], end_ms: u64, queue: &mut dyn Queue) -> Run {
    let t0 = Instant::now();
    let mut jitter = Jitter::default();
    let mut target = TARGET;
    let mut next = arrivals.iter().peekable();
    let (mut short, mut levels) = (0, Vec::new());
    let mut out = Vec::new();
    for ms in (0..end_ms).step_by(5) {
        while let Some(&&(t, n)) = next.peek().filter(|(t, _)| *t <= ms as f64) {
            next.next();
            target = jitter.arrived(t0 + Duration::from_micros((t * 1000.0) as u64), n);
            queue.push(&vec![0.1f32; n]);
        }
        out.clear();
        queue.take(target, 5 * PER_MS, &mut out);
        if ms >= 1000 {
            short += 5 * PER_MS - out.len();
            levels.push(queue.len());
        }
    }
    summarise(short, levels)
}

fn fixture(csv: &str) -> Vec<(f64, usize)> {
    csv.lines()
        .filter_map(|l| l.split_once(','))
        .map(|(t, b)| (t.trim().parse().unwrap(), b.trim().parse::<usize>().unwrap() / 2))
        .collect()
}

#[test]
fn real_poco_screen_on_arrivals_play_without_gaps_and_the_queue_settles_lower() {
    // Measured 17 Oct 2026: POCO X6 Pro, HyperOS 2, screen on.
    let a = fixture(include_str!("fixtures/poco-screen-on-mic-arrivals.csv"));
    let end = a.last().unwrap().0 as u64;
    let new = replay(&a, end, &mut Playout::default());
    let old = replay(&a, end, &mut Legacy::default());
    eprintln!("screen on\n  new {new:?}\n  old {old:?}");
    assert_eq!(new.short_ms, 0);
    assert!(new.median_ms <= old.median_ms && new.p95_ms <= old.p95_ms, "{new:?} vs {old:?}");
}

#[test]
fn real_poco_screen_off_arrivals_play_without_more_gaps_than_before() {
    // Measured 17 Oct 2026: POCO X6 Pro, HyperOS 2, screen off, 19 s: 46 gaps over 100 ms, the longest 201 ms.
    let a = fixture(include_str!("fixtures/poco-screen-off-mic-arrivals.csv"));
    let end = a.last().unwrap().0 as u64;
    let new = replay(&a, end, &mut Playout::default());
    let old = replay(&a, end, &mut Legacy::default());
    eprintln!("screen off\n  new {new:?}\n  old {old:?}");
    assert!(new.short_ms <= old.short_ms.max(10), "{new:?} vs {old:?}");
}

/// A smooth link whose clock runs `ppm` parts per million fast (+) or slow (−) against the PC's, delivering
/// 10 ms lumps, for `secs`.
fn drifting(ppm: f64, secs: u64) -> Vec<(f64, usize)> {
    let mut v = Vec::new();
    let (mut owed, mut t) = (0.0f64, 0.0f64);
    while t < secs as f64 * 1000.0 {
        owed += 10.0 * PER_MS as f64 * (1.0 + ppm / 1e6);
        let n = owed.floor() as usize;
        owed -= n as f64;
        v.push((t, n));
        t += 10.0;
    }
    v
}

#[test]
fn a_phone_clock_running_slow_never_empties_the_queue() {
    // 300 ppm is far worse than real crystals (tens of ppm); 10 minutes of it is 180 ms of audio.
    let a = drifting(-300.0, 600);
    let new = replay(&a, 600_000, &mut Playout::default());
    let old = replay(&a, 600_000, &mut Legacy::default());
    eprintln!("phone slow\n  new {new:?}\n  old {old:?}");
    assert_eq!(new.short_ms, 0, "{new:?}");
    assert!(old.short_ms > 0, "the old playout should have run dry: {old:?}");
}

#[test]
fn a_phone_clock_running_fast_doesnt_grow_the_delay() {
    let a = drifting(300.0, 600);
    let new = replay(&a, 600_000, &mut Playout::default());
    let old = replay(&a, 600_000, &mut Legacy::default());
    eprintln!("phone fast\n  new {new:?}\n  old {old:?}");
    assert_eq!(new.short_ms, 0);
    // The old one let it climb to twice the target before trimming; the new one holds it near the set point.
    assert!(new.settled_ms < 45.0, "{new:?}");
    assert!(new.settled_ms < old.settled_ms, "{new:?} vs {old:?}");
}

#[test]
fn a_queue_left_long_by_the_screen_coming_back_on_is_drawn_down_in_seconds() {
    // 10 ms lumps on time, but the queue starts 200 ms long (as after screen-off bursts), with speech-like audio:
    // 300 ms of tone, then 200 ms of near-silence.
    let tone = |i: usize| if (i / (300 * PER_MS)) % 5 < 3 { 0.3 * ((i as f32) * 0.06).sin() } else { 0.0005 };
    let mut p = Playout::default();
    let mut legacy = Legacy::default();
    let start: Vec<f32> = (0..240 * PER_MS).map(tone).collect();
    p.push(&start);
    legacy.push(&start);
    let mut i = start.len();
    let mut out = Vec::new();
    let mut level_at = |secs: u64, q: &mut dyn Queue, i: &mut usize| {
        for ms in (0..secs * 1000).step_by(5) {
            if ms.is_multiple_of(10) {
                let lump: Vec<f32> = (*i..*i + 10 * PER_MS).map(tone).collect();
                *i += lump.len();
                q.push(&lump);
            }
            out.clear();
            q.take(TARGET, 5 * PER_MS, &mut out);
        }
        q.len() / PER_MS
    };
    let mut j = i;
    let new_ms = level_at(8, &mut p, &mut i);
    let old_ms = level_at(8, &mut legacy, &mut j);
    eprintln!("after 8 s: new {new_ms} ms queued ({} ms dropped in pauses), old {old_ms} ms", p.dropped / PER_MS as u64);
    assert!(new_ms <= 45, "{new_ms} ms still queued");
    assert!(old_ms > new_ms + 50, "{old_ms} vs {new_ms}");
}

#[test]
fn only_pauses_are_dropped_never_speech() {
    // Trim off: catch-up in pauses alone. Every loud sample must come out, in order.
    let cfg = Config { trim: 0.0, trim_big: 0.0, ..Config::default() };
    let mut p = Playout::new(cfg);
    let sig = |i: usize| if (i / (50 * PER_MS)).is_multiple_of(2) { 0.2 + (i % 7) as f32 * 0.01 } else { 0.0 };
    let total = 6 * RATE as usize;
    // Start with 250 ms queued, then feed in real time.
    let mut fed = 250 * PER_MS;
    p.push(&(0..fed).map(sig).collect::<Vec<_>>());
    let mut out = Vec::new();
    while fed < total {
        p.push(&(fed..fed + 5 * PER_MS).map(sig).collect::<Vec<_>>());
        fed += 5 * PER_MS;
        p.take(TARGET, 5 * PER_MS, &mut out);
    }
    let loud_in: Vec<f32> = (0..fed - p.len()).map(sig).filter(|s| *s > 0.1).collect();
    let loud_out: Vec<f32> = out.iter().copied().filter(|s| *s > 0.1).collect();
    assert!(p.dropped > 0, "nothing was dropped");
    assert_eq!(loud_in, loud_out, "speech was dropped or altered");
}

#[test]
fn trimming_doesnt_click() {
    // A 440 Hz tone, with the queue held long so the trim runs at its 0.5 % cap. The step between output samples
    // must stay within what the tone itself does (plus a hair for interpolation); the old skip jumped a sample.
    let amp = 0.5f32;
    let w = 2.0 * std::f32::consts::PI * 440.0 / RATE as f32;
    let max_step = amp * w * 1.05;
    let cfg = Config { quiet: 0.0, ..Config::default() };
    let tone = |i: usize| amp * (w * i as f32).sin();
    let (mut p, mut legacy) = (Playout::new(cfg), Legacy::default());
    let mut fed = 120 * PER_MS;
    let start: Vec<f32> = (0..fed).map(tone).collect();
    p.push(&start);
    legacy.push(&start);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..1000 {
        let lump: Vec<f32> = (fed..fed + 5 * PER_MS).map(tone).collect();
        fed += lump.len();
        p.push(&lump);
        legacy.push(&lump);
        p.take(TARGET, 5 * PER_MS, &mut a);
        legacy.take(TARGET, 5 * PER_MS, &mut b);
    }
    let worst = |v: &[f32]| v.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    eprintln!("largest step: new {:.4}, old {:.4}, tone {:.4}", worst(&a), worst(&b), amp * w);
    assert!(p.ratio() > 1.0, "the trim should be drawing the queue down");
    assert!(worst(&a) <= max_step, "{} > {max_step}", worst(&a));
    assert!(worst(&b) > max_step, "the old skip should have clicked");
}

#[test]
fn on_time_audio_passes_bit_for_bit() {
    // Nothing to correct (refilled to the set point plus one 10 ms lump, which the pulls take back down to the set
    // point): the output is the input, untouched.
    let cfg = Config::default();
    let target = cfg.floor + 10 * PER_MS;
    let mut p = Playout::new(cfg);
    let sig: Vec<f32> = (0..10 * RATE as usize).map(|i| ((i * 7919) % 2000) as f32 / 1000.0 - 1.0).collect();
    let mut out = Vec::new();
    let mut fed = 0;
    for chunk in sig.chunks(10 * PER_MS) {
        p.push(chunk);
        fed += chunk.len();
        p.take(target, 5 * PER_MS, &mut out);
        p.take(target, 5 * PER_MS, &mut out);
    }
    assert_eq!(p.ratio(), 1.0);
    assert_eq!(fed - p.len(), out.len());
    assert_eq!(&sig[..out.len()], &out[..]);
}

#[test]
fn a_backlog_after_a_stall_is_thrown_away() {
    let mut p = Playout::default();
    p.push(&vec![0.1; 900 * PER_MS]);
    p.jump_to(TARGET);
    assert_eq!(p.len(), TARGET);
}

// The jitter sizing, unchanged from before v0.2.

#[test]
fn a_smooth_link_keeps_the_40_ms_queue() {
    let mut j = Jitter::default();
    let t0 = Instant::now();
    let mut target = 0;
    for i in 0..500 {
        target = j.arrived(t0 + Duration::from_millis(i * 10), 480);
    }
    assert_eq!(target, TARGET);
}

#[test]
fn steady_bursts_cost_nothing_and_a_late_one_grows_the_queue_for_5_s() {
    let mut j = Jitter::default();
    let t0 = Instant::now();
    let mut target = 0;
    for i in 0..20 {
        target = j.arrived(t0 + Duration::from_millis(i * 190), 190 * PER_MS);
    }
    assert_eq!(target, TARGET);
    let grown = j.arrived(t0 + Duration::from_millis(20 * 190 + 100), 190 * PER_MS);
    assert_eq!(grown, TARGET + 100 * PER_MS);
    let mut t = 21 * 190 + 100;
    while t < 21 * 190 + 100 + 5200 {
        target = j.arrived(t0 + Duration::from_millis(t), 190 * PER_MS);
        t += 190;
    }
    assert_eq!(target, TARGET);
    assert_eq!(j.arrived(t0 + Duration::from_millis(t + 2000), 190 * PER_MS), MAX_TARGET);
}
