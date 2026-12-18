mod listenbrainz;

use rodio::{ChannelCount, SampleRate};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    Arc,
};
use std::time::UNIX_EPOCH;
use tokio::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
pub struct ScrobbleConfig {
    pub enabled: bool,
    pub listenbrainz_enabled: bool,
    pub threshold_percent: u8,
    pub threshold_seconds: u32,
    pub minimum_track_duration_seconds: u32,
}

impl Default for ScrobbleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listenbrainz_enabled: false,
            threshold_percent: 50,
            threshold_seconds: 240,
            minimum_track_duration_seconds: 30,
        }
    }
}

impl ScrobbleConfig {
    fn threshold_ms(self, duration: u64) -> u64 {
        let percentage = duration.saturating_mul(self.threshold_percent.into());
        percentage
            .div_ceil(100)
            .min(u64::from(self.threshold_seconds) * 1000)
    }
}

pub(crate) struct Scrobbler {
    config: ScrobbleConfig,
    sender: Sender<Listen>,
}

impl Scrobbler {
    pub(crate) fn new(config: ScrobbleConfig, token: Option<String>) -> Option<Self> {
        if !config.enabled
            || !config.listenbrainz_enabled
            || !(1..=100).contains(&config.threshold_percent)
            || !(1..=86_400).contains(&config.threshold_seconds)
            || !(1..=86_400).contains(&config.minimum_track_duration_seconds)
        {
            return None;
        }
        Some(Self {
            config,
            sender: listenbrainz::start(&token?)?,
        })
    }

    pub(crate) fn session(&self, duration: u64, title: String, artist: String) -> Option<Session> {
        if duration == u64::MAX
            || duration < u64::from(self.config.minimum_track_duration_seconds) * 1000
            || [&title, &artist]
                .iter()
                .any(|s| s.trim().is_empty() || s.trim().eq_ignore_ascii_case("unknown"))
        {
            return None;
        }
        Some(Session {
            meter: Arc::default(),
            listen: Some(Listen {
                started_at: 0,
                title,
                artist,
            }),
            threshold_ns: self
                .config
                .threshold_ms(duration)
                .max(listenbrainz::minimum_ms(duration))
                * 1_000_000,
        })
    }

    pub(crate) fn submit_if_eligible(&self, session: &mut Session) {
        if let Some(listen) = session.take_listen() {
            let _ = self.sender.try_send(listen);
        }
    }
}

struct Listen {
    started_at: u64,
    title: String,
    artist: String,
}

pub(crate) struct Session {
    pub(crate) meter: Arc<Meter>,
    listen: Option<Listen>,
    threshold_ns: u64,
}

impl Session {
    fn take_listen(&mut self) -> Option<Listen> {
        let real = self.meter.real_ns.load(Acquire);
        let media = self.meter.media_ns.load(Relaxed);
        let started_at = self.meter.started_at.load(Relaxed);
        if started_at == 0 || media.min(real) < self.threshold_ns {
            return None;
        }
        let mut listen = self.listen.take()?;
        listen.started_at = started_at;
        Some(listen)
    }
}

#[derive(Default)]
pub(crate) struct Meter {
    started_at: AtomicU64,
    media_ns: AtomicU64,
    real_ns: AtomicU64,
    speed: AtomicU32,
}

impl Meter {
    pub(crate) fn set_speed(&self, speed: f32) {
        self.speed.store(speed.to_bits(), Relaxed);
    }
}

pub(crate) struct SampleMeter {
    meter: Arc<Meter>,
    remainder: (f64, f64),
}

impl SampleMeter {
    pub(crate) fn new(meter: Arc<Meter>) -> Self {
        Self {
            meter,
            remainder: (0.0, 0.0),
        }
    }

    pub(crate) fn count(&mut self, rate: SampleRate, channels: ChannelCount) {
        let started_at = &self.meter.started_at;
        if started_at.load(Relaxed) == 0 {
            let time = UNIX_EPOCH.elapsed().unwrap_or_default().as_secs();
            let _ = started_at.compare_exchange(0, time, Relaxed, Relaxed);
        }
        let sample_ns = 1e9 / (f64::from(rate.get()) * f64::from(channels.get()));
        let speed = f32::from_bits(self.meter.speed.load(Relaxed));
        let media = self.remainder.0 + sample_ns;
        let real = self.remainder.1 + sample_ns / f64::from(speed);
        let (media_ns, real_ns) = (media.round(), real.round());
        // Publish before returning the sample. Rodio can defer source destruction.
        self.meter.media_ns.fetch_add(media_ns as u64, Relaxed);
        self.meter.real_ns.fetch_add(real_ns as u64, Release);
        self.remainder = (media - media_ns, real - real_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::equalizer::EqSource;
    use rodio::{buffer::SamplesBuffer, Source};
    use std::time::Duration;

    fn metered(channels: ChannelCount, rate: u32, length: usize, meter: Arc<Meter>) -> impl Source {
        let mut source = EqSource::new(
            SamplesBuffer::new(channels, SampleRate::new(rate).unwrap(), vec![1.0; length]),
            Arc::default(),
        );
        source.meter = Some(SampleMeter::new(meter));
        source
    }

    #[test]
    fn accounting_survives_recovery_but_not_a_new_session() {
        let config = ScrobbleConfig::default();
        assert!(Scrobbler::new(config, Some("test".into())).is_none());
        let scrobbler = Scrobbler {
            config,
            sender: tokio::sync::mpsc::channel(1).0,
        };
        let make_session = || {
            scrobbler
                .session(30_000, "Title".into(), "Artist".into())
                .unwrap()
        };
        let mut session = make_session();
        assert_eq!(config.threshold_ms(1_000_000), 240_000);
        assert_eq!(session.threshold_ns, 15_000_000_000);
        assert!(scrobbler
            .session(29_999, "Title".into(), "Artist".into())
            .is_none());
        let meter = session.meter.clone();
        meter.set_speed(2.0);
        let mut source =
            metered(ChannelCount::new(2).unwrap(), 4, 240, meter.clone()).pausable(true);
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(meter.started_at.load(Relaxed), 0);
        source.try_seek(Duration::from_secs(10)).unwrap();
        source.set_paused(false);
        source.for_each(drop);
        assert_eq!(meter.media_ns.load(Relaxed), 20_000_000_000);
        assert_eq!(meter.real_ns.load(Relaxed), 10_000_000_000);
        assert!(session.take_listen().is_none());
        meter.set_speed(1.0);
        let (player, mut recovered) = rodio::Player::new();
        player.append(metered(ChannelCount::MIN, 48_000, 240_001, meter.clone()));
        recovered.by_ref().take(239_999).for_each(drop);
        assert!(session.take_listen().is_none());
        assert!(recovered.next().is_some());
        player.stop();
        assert!(!player.empty());
        let accepted = session.take_listen().unwrap();
        assert_eq!(accepted.title, "Title");
        assert!(session.take_listen().is_none());
        let mut repeated = make_session();
        metered(ChannelCount::MIN, 8, 120, meter).for_each(drop);
        assert!(repeated.take_listen().is_none());
    }
}
