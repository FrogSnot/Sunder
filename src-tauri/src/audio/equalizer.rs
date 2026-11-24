use std::sync::{Arc, RwLock, RwLockReadGuard};

use rodio::Source;

pub const BAND_COUNT: usize = 10;

/// Acquire a read guard on the eq settings, recovering from a poisoned lock
/// by returning the inner (possibly partially-mutated) state. In a
/// `panic = "unwind"` build, a panic in an IPC writer such as `set_eq_gains`
/// or `set_eq_enabled` can poison this lock; the next cpal callback in
/// `EqSource::refresh` can then recover the guard instead of panicking on a
/// `PoisonError`. The release profile sets `panic = "abort"` in Cargo.toml,
/// so its first panic terminates the process before any lock is poisoned.
/// This helper is defense in depth for debug/unwind builds or a future
/// release-profile migration. It cannot contain panics originating in cpal
/// or rodio internals. The audio thread is the sole writer for playback
/// state, volume, and speed, while IPC reads those separate locks. The EQ
/// lock's relevant direction is IPC write to cpal callback read.
pub(crate) fn read_eq_recovered<'a>(
    lock: &'a Arc<RwLock<EqSettings>>,
) -> RwLockReadGuard<'a, EqSettings> {
    lock.read().unwrap_or_else(|p| p.into_inner())
}

const BAND_FREQUENCIES: [f32; BAND_COUNT] = [
    32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

const Q_FACTOR: f32 = 1.414;

#[derive(Clone)]
pub struct EqSettings {
    pub enabled: bool,
    pub gains: [f32; BAND_COUNT],
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            gains: [0.0; BAND_COUNT],
        }
    }
}

struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

struct BiquadState {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl BiquadState {
    fn new() -> Self {
        Self {
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, c: &BiquadCoeffs, x: f64) -> f64 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

fn peaking_eq(freq: f32, gain_db: f32, q: f32, sr: f32) -> BiquadCoeffs {
    let a = 10.0_f64.powf(gain_db as f64 / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * freq as f64 / sr as f64;
    let sin_w0 = w0.sin();
    let cos_w0 = w0.cos();
    let alpha = sin_w0 / (2.0 * q as f64);

    let a0 = 1.0 + alpha / a;
    BiquadCoeffs {
        b0: (1.0 + alpha * a) / a0,
        b1: (-2.0 * cos_w0) / a0,
        b2: (1.0 - alpha * a) / a0,
        a1: (-2.0 * cos_w0) / a0,
        a2: (1.0 - alpha / a) / a0,
    }
}

pub struct EqSource<S: Source<Item = f32>> {
    pub(crate) meter: Option<crate::scrobbling::SampleMeter>,
    inner: S,
    settings: Arc<RwLock<EqSettings>>,
    states: Vec<Vec<BiquadState>>,
    coeffs: Vec<BiquadCoeffs>,
    cached_gains: [f32; BAND_COUNT],
    enabled: bool,
    channels: u16,
    sample_rate: u32,
    channel_idx: u16,
    fade_samples: usize,
    fade_counter: usize,
}

impl<S: Source<Item = f32>> EqSource<S> {
    pub fn new(inner: S, settings: Arc<RwLock<EqSettings>>) -> Self {
        // rodio 0.22 (cpal 0.18) returns NonZero channel counts and sample
        // rates; store them as the plain integers the DSP path uses.
        let channels = inner.channels().get();
        let sample_rate = inner.sample_rate().get();

        let states = (0..channels)
            .map(|_| (0..BAND_COUNT).map(|_| BiquadState::new()).collect())
            .collect();

        let coeffs = BAND_FREQUENCIES
            .iter()
            .map(|&f| peaking_eq(f, 0.0, Q_FACTOR, sample_rate as f32))
            .collect();

        let enabled = read_eq_recovered(&settings).enabled;

        Self {
            inner,
            meter: None,
            settings,
            states,
            coeffs,
            cached_gains: [0.0; BAND_COUNT],
            enabled,
            channels,
            sample_rate,
            channel_idx: 0,
            fade_samples: (sample_rate as f32 * 0.15) as usize, // 150ms fade
            fade_counter: 0,
        }
    }

    fn refresh(&mut self) {
        let s = read_eq_recovered(&self.settings);
        self.enabled = s.enabled;
        if s.gains != self.cached_gains {
            self.cached_gains = s.gains;
            self.coeffs = BAND_FREQUENCIES
                .iter()
                .zip(self.cached_gains.iter())
                .map(|(&f, &g)| peaking_eq(f, g, Q_FACTOR, self.sample_rate as f32))
                .collect();
        }
    }
}

impl<S: Source<Item = f32>> Iterator for EqSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        // A zero-channel source cannot advance the interleaving cursor. Keep
        // the runtime length check so a future construction change cannot
        // turn the state lookup below into an out-of-bounds panic.
        if self.channels == 0 || self.states.len() != self.channels as usize {
            return None;
        }

        let ch = self.channel_idx as usize;
        if ch >= self.states.len() {
            return None;
        }

        let sample = self.inner.next();
        if let Some(meter) = &mut self.meter {
            if sample.is_some() {
                meter.count(self.inner.sample_rate(), self.inner.channels());
            } else {
                meter.flush();
            }
        }
        let sample = sample?;
        self.channel_idx = (self.channel_idx + 1) % self.channels;

        if ch == 0 {
            self.refresh();
        }

        let sample = if sample.is_nan() { 0.0 } else { sample };
        let mut out = if self.enabled {
            let mut v = sample as f64;
            for (i, state) in self.states[ch].iter_mut().enumerate() {
                v = state.process(&self.coeffs[i], v);
            }
            v.clamp(-1.0, 1.0) as f32
        } else {
            sample
        };

        // Simple fade-in to prevent pops on start/seek
        if self.fade_counter < self.fade_samples {
            let t = self.fade_counter as f32 / self.fade_samples as f32;
            out *= t * t; // Quadratic fade-in
            if ch == (self.channels - 1) as usize {
                self.fade_counter += 1;
            }
        }

        Some(out)
    }
}

impl<S: Source<Item = f32>> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        // rodio 0.22 (cpal 0.18): Source::channels returns NonZero<u16>.
        rodio::ChannelCount::new(self.channels)
            .expect("EqSource rejects zero-channel sources at construction")
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        // rodio 0.22 (cpal 0.18): Source::sample_rate returns NonZero<u32>.
        rodio::SampleRate::new(self.sample_rate).expect("sample rate is always nonzero")
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: std::time::Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)?;
        // Reset state on seek to prevent filter ring/transient pops
        for ch_states in &mut self.states {
            for state in ch_states {
                *state = BiquadState::new();
            }
        }
        self.fade_counter = 0;
        self.channel_idx = 0;
        Ok(())
    }
}
