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

/// Stand-in handed to the frontend in place of a stored token. It is ASCII so
/// it can never be confused with a real one, and the patch path refuses it, so
/// it cannot be written back to disk by accident.
pub(crate) const TOKEN_MASK: &str = "********";

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ScrobbleConfig {
    pub enabled: bool,
    pub listenbrainz_enabled: bool,
    pub threshold_percent: u8,
    pub threshold_seconds: u32,
    pub minimum_track_duration_seconds: u32,
    /// ListenBrainz user token. Stored here so it can be set from the app
    /// instead of only from the environment. `SUNDER_LISTENBRAINZ_TOKEN`
    /// still wins when it is set, so the token can stay out of this file.
    pub listenbrainz_token: Option<String>,
}

/// The token must never reach a log line, so Debug redacts it rather than
/// deriving the whole struct.
impl std::fmt::Debug for ScrobbleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrobbleConfig")
            .field("enabled", &self.enabled)
            .field("listenbrainz_enabled", &self.listenbrainz_enabled)
            .field("threshold_percent", &self.threshold_percent)
            .field("threshold_seconds", &self.threshold_seconds)
            .field(
                "minimum_track_duration_seconds",
                &self.minimum_track_duration_seconds,
            )
            .field(
                "listenbrainz_token",
                &self.listenbrainz_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for ScrobbleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listenbrainz_enabled: false,
            threshold_percent: 50,
            threshold_seconds: 240,
            minimum_track_duration_seconds: 30,
            listenbrainz_token: None,
        }
    }
}

impl ScrobbleConfig {
    fn effective_token(&self, env_token: Option<String>) -> Option<String> {
        if !self.enabled
            || !self.listenbrainz_enabled
            || !(1..=100).contains(&self.threshold_percent)
            || !(1..=86_400).contains(&self.threshold_seconds)
            || !(1..=86_400).contains(&self.minimum_track_duration_seconds)
        {
            return None;
        }
        resolve_token(env_token, self.listenbrainz_token.as_deref())
    }

    fn eligible_threshold_ns(&self, duration: u64) -> Option<u64> {
        if duration == u64::MAX || duration < u64::from(self.minimum_track_duration_seconds) * 1000
        {
            return None;
        }
        Some(
            self.threshold_ms(duration)
                .max(listenbrainz::minimum_ms(duration))
                * 1_000_000,
        )
    }

    fn threshold_ms(&self, duration: u64) -> u64 {
        let percentage = duration.saturating_mul(self.threshold_percent.into());
        percentage
            .div_ceil(100)
            .min(u64::from(self.threshold_seconds) * 1000)
    }
}

pub(crate) struct Scrobbler {
    config: ScrobbleConfig,
    worker: listenbrainz::Worker,
}

/// Pick the token to use. An explicit environment variable outranks the value
/// stored in config.json, so a token can stay out of the file on disk. Blank or
/// whitespace-only values mean "not configured" in both places.
pub(crate) fn resolve_token(env_token: Option<String>, stored: Option<&str>) -> Option<String> {
    let token = env_token.or_else(|| stored.map(str::to_string))?;
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(token.to_string())
}

impl Scrobbler {
    pub(crate) fn new(mut config: ScrobbleConfig, env_token: Option<String>) -> Option<Self> {
        config.listenbrainz_token = config.effective_token(env_token);
        Self::start(config)
    }

    fn start(config: ScrobbleConfig) -> Option<Self> {
        let worker = listenbrainz::start(config.listenbrainz_token.as_deref()?)?;
        Some(Self { config, worker })
    }

    pub(crate) fn reconfigure(
        active: &mut Option<Self>,
        session: &mut Option<Session>,
        mut config: ScrobbleConfig,
        env_token: Option<String>,
    ) {
        config.listenbrainz_token = config.effective_token(env_token);
        if let Some(current) = active {
            if current.config.listenbrainz_token == config.listenbrainz_token {
                // Keep the validated worker, its rate limit and the single-use listen.
                if let Some(play) = session {
                    if let Some(threshold) = config.eligible_threshold_ns(play.duration) {
                        play.threshold_ns = threshold;
                    } else {
                        *session = None;
                    }
                }
                current.config = config;
                return;
            }
        }

        // Never finalize or transfer a play across an opt-out or account change.
        *session = None;
        *active = None;
        *active = Self::start(config);
    }

    pub(crate) fn session(&self, duration: u64, title: String, artist: String) -> Option<Session> {
        if [&title, &artist]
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
            duration,
            threshold_ns: self.config.eligible_threshold_ns(duration)?,
        })
    }

    pub(crate) fn submit_if_eligible(&self, session: &mut Session) {
        if let Some(listen) = session.take_listen() {
            let _ = self.worker.sender.try_send(listen);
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
    duration: u64,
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

/// `speed` must start at 1.0, not the bit pattern 0.0 that `derive(Default)`
/// would give it: `count` divides by it, and dividing by zero would saturate the
/// counters. Written out rather than derived so the sentinel is explicit.
pub(crate) struct Meter {
    started_at: AtomicU64,
    media_ns: AtomicU64,
    real_ns: AtomicU64,
    speed: AtomicU32,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            started_at: AtomicU64::default(),
            media_ns: AtomicU64::default(),
            real_ns: AtomicU64::default(),
            speed: AtomicU32::new(1.0f32.to_bits()),
        }
    }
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
    use crate::config::ScrobblePatch;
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
    fn env_token_outranks_the_stored_one() {
        // The environment wins so a token can stay out of config.json.
        assert_eq!(
            resolve_token(Some("env".into()), Some("stored")),
            Some("env".to_string())
        );
        // With no environment value the stored one is used.
        assert_eq!(
            resolve_token(None, Some("stored")),
            Some("stored".to_string())
        );
        // Nothing anywhere means not configured.
        assert_eq!(resolve_token(None, None), None);
    }

    #[test]
    fn blank_tokens_are_not_tokens() {
        for blank in ["", "   ", "\t", "\n"] {
            assert_eq!(resolve_token(Some(blank.into()), None), None, "{blank:?}");
            assert_eq!(resolve_token(None, Some(blank)), None, "{blank:?}");
        }
        // Surrounding whitespace is trimmed, not carried into the header.
        assert_eq!(
            resolve_token(Some("  abc  ".into()), None),
            Some("abc".to_string())
        );
    }

    #[test]
    fn the_mask_is_never_mistaken_for_a_token() {
        // The mask is what the read path shows the webview. Saving it back must
        // leave the stored token untouched rather than overwrite it.
        let current = ScrobbleConfig {
            listenbrainz_token: Some("real-token".into()),
            ..ScrobbleConfig::default()
        };
        let patch = ScrobblePatch {
            listenbrainz_token: Some(TOKEN_MASK.into()),
            ..ScrobblePatch::default()
        };
        assert_eq!(
            patch.apply(current.clone()).listenbrainz_token,
            Some("real-token".to_string())
        );
        // Clearing is explicit and unambiguous.
        let clear = ScrobblePatch {
            listenbrainz_token: Some(String::new()),
            ..ScrobblePatch::default()
        };
        assert_eq!(clear.apply(current).listenbrainz_token, None);
    }

    #[test]
    fn scrobble_config_debug_redacts_the_token() {
        let config = ScrobbleConfig {
            listenbrainz_token: Some("super-secret".into()),
            ..ScrobbleConfig::default()
        };
        let printed = format!("{config:?}");
        assert!(!printed.contains("super-secret"), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
    }

    #[tokio::test]
    async fn account_changes_and_opt_out_retire_the_queue_and_play() {
        let mut config = ScrobbleConfig {
            enabled: true,
            listenbrainz_enabled: true,
            listenbrainz_token: Some("first".into()),
            ..Default::default()
        };
        let mut active = Scrobbler::new(config.clone(), None);
        for i in 0..16 {
            let old = active.as_ref().unwrap();
            let sender = old.worker.sender.clone();
            let mut play = old.session(60_000, "Track".into(), "Artist".into());
            let meter = play.as_ref().unwrap().meter.clone();
            let mut source = metered(ChannelCount::MIN, 1, 60, meter);
            assert_eq!(source.by_ref().take(29).count(), 29);
            config.listenbrainz_token = Some(format!("replacement-{i}"));
            config.enabled = i != 15;
            Scrobbler::reconfigure(&mut active, &mut play, config.clone(), None);
            assert!(play.is_none());
            assert_eq!(source.count(), 31);
            // Even an extra sender cannot keep the cancelled worker alive.
            tokio::time::timeout(Duration::from_secs(3), sender.closed())
                .await
                .unwrap();
        }
        assert!(active.is_none());
    }

    #[test]
    fn same_account_rechecks_eligibility_without_replaying() {
        let mut config = ScrobbleConfig {
            enabled: true,
            listenbrainz_enabled: true,
            ..Default::default()
        };
        let env = Some("override".to_string());
        let mut active = Scrobbler::new(config.clone(), env.clone());
        let old = active.as_ref().unwrap();
        let sender = old.worker.sender.clone();
        let mut play = old.session(60_000, "Track".into(), "Artist".into());
        let meter = play.as_ref().unwrap().meter.clone();
        let mut source = metered(ChannelCount::MIN, 1, 60, meter);
        source.by_ref().take(30).for_each(drop);
        config.listenbrainz_token = Some("ignored".into());
        config.threshold_percent = 75;
        Scrobbler::reconfigure(&mut active, &mut play, config.clone(), env.clone());
        assert!(sender.same_channel(&active.as_ref().unwrap().worker.sender));
        assert!(play.as_mut().unwrap().take_listen().is_none());
        source.take(15).for_each(drop);
        assert!(play.as_mut().unwrap().take_listen().is_some());
        config.threshold_percent = 50;
        Scrobbler::reconfigure(&mut active, &mut play, config.clone(), env.clone());
        assert!(play.as_mut().unwrap().take_listen().is_none());
        config.minimum_track_duration_seconds = 61;
        Scrobbler::reconfigure(&mut active, &mut play, config, env);
        assert!(play.is_none());
    }

    #[test]
    fn accounting_survives_recovery_but_not_a_new_session() {
        let config = ScrobbleConfig::default();
        assert!(Scrobbler::new(config.clone(), Some("test".into())).is_none());
        let scrobbler = Scrobbler {
            config: config.clone(),
            worker: listenbrainz::start("synthetic").unwrap(),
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
