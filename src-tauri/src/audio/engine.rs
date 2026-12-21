use std::ffi::c_void;
use std::io::{self, BufRead, Read};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rodio::mixer::Mixer;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig, SeekDirection,
};
use tauri::{Emitter, Manager};

use crate::process::NoWindow;
use crate::scrobbling::{SampleMeter, Scrobbler, Session};

/// Wrapper to send a raw HWND pointer across threads.
/// SAFETY: The HWND outlives the audio thread (it's the main window).
struct RawHwnd(*mut c_void);
unsafe impl Send for RawHwnd {}

use super::equalizer::{EqSettings, EqSource};
use super::state::PlaybackState;

const FADE_STEPS: u32 = 10;
const FADE_STEP_MS: u64 = 10;
const MEDIA_SEEK_STEP: Duration = Duration::from_secs(5);

type PlaybackSource = EqSource<Decoder<io::BufReader<std::fs::File>>>;

pub enum AudioCommand {
    Play {
        video_id: String,
        duration_ms: u64,
        title: String,
        artist: String,
    },
    Prepared {
        session_id: usize,
        source: Box<PlaybackSource>,
        duration_ms: u64,
        resume_ms: u64,
    },
    Buffering {
        session_id: usize,
    },
    LoadFailed {
        session_id: usize,
        video_id: String,
        error: String,
    },
    Pause,
    Resume,
    Stop,
    SetVolume(f32),
    Seek(f64),
    SeekRelative {
        direction: SeekDirection,
        offset: Duration,
        session_id: usize,
    },
    UpdateMetadata {
        title: String,
        artist: String,
        thumbnail: String,
        track_id: String,
    },
    SetRepeat(String),
    SetSpeed(f32),
    RetryDevice,
    /// Rebuild the scrobbler from the current settings. Sent after a config
    /// save so enabling, disabling, or changing the token takes effect without
    /// a relaunch.
    SetScrobbling {
        config: crate::scrobbling::ScrobbleConfig,
        env_token: Option<String>,
    },
}

pub struct AudioHandle {
    tx: std::sync::mpsc::Sender<AudioCommand>,
    pub state: Arc<RwLock<PlaybackState>>,
    pub position_ms: Arc<AtomicU64>,
    pub duration_ms: Arc<AtomicU64>,
    pub volume: Arc<RwLock<f32>>,
    pub speed: Arc<RwLock<f32>>,
    pub eq_settings: Arc<RwLock<EqSettings>>,
    #[allow(dead_code)]
    pub current_session: Arc<AtomicUsize>,
}

impl AudioHandle {
    pub(crate) fn new(app: tauri::AppHandle, scrobbler: Option<Scrobbler>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let state = Arc::new(RwLock::new(PlaybackState::Idle));
        let position_ms = Arc::new(AtomicU64::new(0));
        let duration_ms = Arc::new(AtomicU64::new(0));
        let volume = Arc::new(RwLock::new(0.8_f32));
        let speed = Arc::new(RwLock::new(1.0_f32));
        let eq_settings = Arc::new(RwLock::new(EqSettings::default()));
        let current_session = Arc::new(AtomicUsize::new(0));

        let handle = Self {
            tx: tx.clone(),
            state: state.clone(),
            position_ms: position_ms.clone(),
            duration_ms: duration_ms.clone(),
            volume: volume.clone(),
            speed: speed.clone(),
            eq_settings: eq_settings.clone(),
            current_session: current_session.clone(),
        };

        let hwnd = Self::extract_hwnd(&app);

        let app_handle = app.app_handle().clone();
        let current_session_clone = current_session.clone();
        let tx_clone = tx.clone();

        if let Err(e) = std::thread::Builder::new()
            .name("sunder-audio".into())
            .spawn(move || {
                audio_thread(
                    tx_clone,
                    rx,
                    state,
                    position_ms,
                    duration_ms,
                    volume,
                    speed,
                    eq_settings,
                    app_handle,
                    current_session_clone,
                    hwnd,
                    scrobbler,
                );
            })
        {
            eprintln!("[sunder] FATAL: failed to spawn audio thread: {e}");
            let _ = app.emit(
                "audio-thread-failed",
                serde_json::json!({
                    "error": e.to_string(),
                }),
            );
        }
        handle
    }

    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.tx.send(cmd);
    }

    /// Extract the main window's HWND for souvlaki on Windows.
    /// Returns None on Linux/macOS where HWND is not needed.
    fn extract_hwnd(app: &tauri::AppHandle) -> Option<RawHwnd> {
        #[cfg(target_os = "windows")]
        {
            use tauri::Manager;
            app.get_webview_window("main")
                .and_then(|w| w.hwnd().ok())
                .map(|h| RawHwnd(h.0 as *mut c_void))
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
            None
        }
    }
}

fn ytdlp_bin(app: &tauri::AppHandle) -> String {
    crate::extraction::ytdlp::resolve_bin_for(app)
}

/// Estimated media position. An active epoch advances at the playback speed.
/// A paused epoch holds its last media position, including after a seek.
struct PositionEpoch {
    source_ms: u64,
    started_at: Option<Instant>,
    speed: f32,
}

#[derive(Clone, Copy)]
struct UnderrunSnapshot {
    started_at: Instant,
    position_ms: u64,
}

impl UnderrunSnapshot {
    fn freeze(self, epoch: &mut PositionEpoch) -> u64 {
        epoch.source_ms = self.position_ms;
        epoch.started_at = None;
        self.position_ms
    }
}

impl Default for PositionEpoch {
    fn default() -> Self {
        Self {
            source_ms: 0,
            started_at: None,
            speed: 1.0,
        }
    }
}

impl PositionEpoch {
    fn start(source_ms: u64, speed: f32, now: Instant) -> Self {
        Self {
            source_ms,
            started_at: Some(now),
            speed,
        }
    }

    fn position_at(&self, now: Instant) -> u64 {
        let Some(start) = self.started_at else {
            return self.source_ms;
        };
        let wall_ms = now.saturating_duration_since(start).as_millis();
        self.source_ms
            .saturating_add((wall_ms as f64 * self.speed as f64) as u64)
    }

    fn pause(&mut self, now: Instant) -> u64 {
        self.source_ms = self.position_at(now);
        self.started_at = None;
        self.source_ms
    }

    fn resume(&mut self, now: Instant) {
        self.started_at.get_or_insert(now);
    }

    fn seek(&mut self, target_ms: u64, now: Instant) {
        self.source_ms = target_ms;
        self.started_at = self.started_at.map(|_| now);
    }

    fn set_speed(&mut self, speed: f32, now: Instant) {
        self.seek(self.position_at(now), now);
        self.speed = speed;
    }
}

fn relative_seek_target_ms(
    current_ms: u64,
    duration_ms: u64,
    direction: SeekDirection,
    offset: Duration,
) -> u64 {
    let offset_ms = offset.as_millis().min(u128::from(u64::MAX)) as u64;

    match direction {
        SeekDirection::Forward => {
            let target = current_ms.saturating_add(offset_ms);
            if duration_ms > 0 {
                target.min(duration_ms)
            } else {
                target
            }
        }
        SeekDirection::Backward => current_ms.saturating_sub(offset_ms),
    }
}

/// Which route the acquisition ladder selected. Returned alongside the sink so
/// callers and tests can tell the fallback rungs apart (issue #43).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioRoute {
    /// cpal's native PipeWire host.
    PipeWire,
    /// Legacy ALSA "pulse" PCM alias (commit 2202eea behavior).
    PulseAlsa,
    /// cpal/rodio default host/device chain (old try_default behavior).
    SystemDefault,
}

impl AudioRoute {
    fn label(self) -> &'static str {
        match self {
            AudioRoute::PipeWire => "native PipeWire host (pavucontrol default sink)",
            AudioRoute::PulseAlsa => "PulseAudio ALSA 'pulse' PCM (pavucontrol default sink)",
            AudioRoute::SystemDefault => "cpal default output",
        }
    }
}

/// Walk the acquisition ladder and report which rung opened. Split from
/// [`acquire_output_stream`] so the preference order is directly testable.
#[cfg(target_os = "linux")]
fn open_output_by_route() -> Result<(AudioRoute, MixerDeviceSink, Mixer), String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    use rodio::cpal::HostId;

    // 1. Native PipeWire host. PipeWire tracks the session default sink, so
    //    playback follows the pavucontrol selection without any sniffing.
    if rodio::cpal::available_hosts().contains(&HostId::PipeWire) {
        if let Ok(host) = rodio::cpal::host_from_id(HostId::PipeWire) {
            if let Some(dev) = host.default_output_device() {
                match DeviceSinkBuilder::from_device(dev).and_then(|b| b.open_stream()) {
                    Ok(sink) => {
                        let mixer = sink.mixer().clone();
                        return Ok((AudioRoute::PipeWire, sink, mixer));
                    }
                    Err(e) => {
                        eprintln!(
                            "[sunder] audio: PipeWire host open failed ({e}); trying legacy 'pulse' PCM"
                        );
                    }
                }
            } else {
                eprintln!(
                    "[sunder] audio: PipeWire host has no default output device; trying legacy 'pulse' PCM"
                );
            }
        }
    }

    // 2. Legacy: ALSA "pulse" PCM alias via the ALSA host (commit 2202eea).
    let alsa_host = rodio::cpal::host_from_id(HostId::Alsa)
        .map_err(|e| format!("ALSA host unavailable: {e}"))?;
    if let Ok(devices) = alsa_host.devices() {
        // description().driver() is the PCM id; matching on it avoids opening
        // devices during the scan (cpal 0.18 deliberately defers opens).
        if let Some(pulse_dev) = devices
            .into_iter()
            .find(|d| {
                d.description()
                    .ok()
                    .and_then(|desc| desc.driver().map(|s| s.to_string()))
                    .as_deref()
                    == Some("pulse")
            })
        {
            match DeviceSinkBuilder::from_device(pulse_dev).and_then(|b| b.open_stream()) {
                Ok(sink) => {
                    let mixer = sink.mixer().clone();
                    return Ok((AudioRoute::PulseAlsa, sink, mixer));
                }
                Err(e) => {
                    eprintln!(
                        "[sunder] audio: PulseAudio 'pulse' PCM open failed ({e}); falling back to cpal default"
                    );
                }
            }
        }
    }

    // 3. cpal/rodio default chain.
    DeviceSinkBuilder::open_default_sink()
        .map(|sink| {
            let mixer = sink.mixer().clone();
            (AudioRoute::SystemDefault, sink, mixer)
        })
        .map_err(|e| e.to_string())
}

/// Non-Linux: the platform default device is already the session default.
#[cfg(not(target_os = "linux"))]
fn open_output_by_route() -> Result<(AudioRoute, MixerDeviceSink, Mixer), String> {
    DeviceSinkBuilder::open_default_sink()
        .map(|sink| {
            let mixer = sink.mixer().clone();
            (AudioRoute::SystemDefault, sink, mixer)
        })
        .map_err(|e| e.to_string())
}

/// Acquire an audio output sink that honors the user's PipeWire/PulseAudio
/// pavucontrol default on Linux (issue #43). Preference order:
/// native PipeWire host, then the legacy ALSA "pulse" PCM alias
/// (commit 2202eea behavior), then the cpal/rodio default chain. Returns the
/// owned [`MixerDeviceSink`] (the old `OutputStream`) plus the [`Mixer`] the
/// sink hands out for appending players.
fn acquire_output_stream() -> Result<(MixerDeviceSink, Mixer), String> {
    let (route, sink, mixer) = open_output_by_route()?;
    eprintln!("[sunder] audio: {}", route.label());
    Ok((sink, mixer))
}

#[cfg(all(test, target_os = "linux"))]
mod route_tests {
    use super::*;

    /// Runtime smoke test for issue #43: on a live PipeWire session
    /// (XDG_RUNTIME_DIR/pipewire-0 socket present) the native PipeWire host
    /// must be the rung that opens. On hosts without a PipeWire session
    /// (CI runners) the ladder must still terminate without panicking.
    #[test]
    fn preferred_route_follows_session() {
        let pipewire_session = std::env::var("XDG_RUNTIME_DIR")
            .map(|dir| std::path::Path::new(&dir).join("pipewire-0").exists())
            .unwrap_or(false);
        match open_output_by_route() {
            Ok((route, sink, _mixer)) => {
                drop(sink);
                if pipewire_session {
                    assert_eq!(
                        route,
                        AudioRoute::PipeWire,
                        "native PipeWire host must be preferred on a PipeWire session (issue #43)"
                    );
                }
            }
            Err(e) => {
                assert!(
                    !pipewire_session,
                    "PipeWire socket exists but no output route opened: {e}"
                );
            }
        }
    }
}

/// Fade structures for inline processing. Module-scoped so `RecoveryContext`
/// (and any future helper) can hold an `&mut Option<ActiveFade>`.
enum FadeAction {
    Pause,
    SetVolume,
}

struct ActiveFade {
    start_vol: f32,
    target_vol: f32,
    steps_total: u32,
    steps_taken: u32,
    action: FadeAction,
}

/// Shared audio-thread closure state used by `attempt_underrun_recovery` and
/// `rebuild_stream_and_replay`. Bundles ambient Arc/Handle refs and the
/// mutable playback-state refs the helpers mutate. Borrow-checked via lifetime.
struct RecoveryContext<'a> {
    tx: &'a std::sync::mpsc::Sender<AudioCommand>,
    state: &'a Arc<RwLock<PlaybackState>>,
    app: &'a tauri::AppHandle,
    position_ms: &'a Arc<AtomicU64>,
    duration_ms: &'a Arc<AtomicU64>,
    volume: &'a Arc<RwLock<f32>>,
    speed: &'a Arc<RwLock<f32>>,
    current_session: &'a Arc<AtomicUsize>,
    eq_settings: &'a Arc<RwLock<EqSettings>>,
    active_id: &'a mut Option<String>,
    sink: &'a mut Option<Player>,

    _stream: &'a mut Option<MixerDeviceSink>,
    stream_handle: &'a mut Option<Mixer>,
    epoch: &'a mut PositionEpoch,
    active_fade: &'a mut Option<ActiveFade>,
}

/// Outcome of a rebuild+replay attempt. Lets the caller distinguish a
/// successful replay schedule from cache-cold / no-replay-id / device-fatal
/// so it can mirror LoadFailed semantics on the failure paths (BLOCKER fix).
enum RebuildOutcome {
    /// Source loader spawned, or there was no active player to replay.
    ReplayScheduled,
    /// The player needs replay but there is no track ID.
    ReplaySkipped,
    /// Replay needs a track with neither a cached nor an offline copy.
    CacheCold,
    /// OutputStream::try_default failed. Helper already emitted audio-device-lost
    /// before returning; caller preserves that NoDevice state.
    StreamFatal,
}

/// Underrun recovery: freeze epoch at the live speed, drop sink+stream,
/// rebuild via system default. On CacheCold/ReplaySkipped/StreamFatal: mirror
/// the LoadFailed arm (set state=Idle, clear active_id, emit playback-error).
fn attempt_underrun_recovery(
    ctx: &mut RecoveryContext<'_>,
    snapshot: UnderrunSnapshot,
) -> RebuildOutcome {
    let detected_at = chrono::Utc::now().to_rfc3339();
    let snapshot_pos_ms = snapshot.freeze(ctx.epoch);
    eprintln!(
        "[sunder-undo] underrun_recovery ts={detected_at} pos={}ms video_id={:?}",
        snapshot_pos_ms, ctx.active_id,
    );
    let snapshot_session = ctx.current_session.load(Ordering::SeqCst);
    let replay_id_owned = ctx.active_id.clone();
    *ctx.active_fade = None;
    let outcome = rebuild_stream_and_replay(
        ctx,
        replay_id_owned,
        true,
        snapshot_pos_ms,
        snapshot_session,
    );
    match outcome {
        RebuildOutcome::ReplayScheduled => {
            let _ = ctx.app.emit(
                "audio-recovery",
                serde_json::json!({
                    "position_ms": snapshot_pos_ms,
                    "video_id": ctx.active_id,
                    "device_name": None::<String>,
                    "recovery_kind": "underrun",
                }),
            );
            RebuildOutcome::ReplayScheduled
        }
        RebuildOutcome::ReplaySkipped | RebuildOutcome::CacheCold => {
            *ctx.state.write().unwrap() = PlaybackState::Idle;
            let id_for_err = ctx.active_id.clone().unwrap_or_default();
            *ctx.active_id = None;
            emit_state(
                ctx.app,
                ctx.state,
                ctx.position_ms,
                ctx.duration_ms,
                ctx.volume,
                ctx.speed,
            );
            let _ = ctx.app.emit(
                "playback-error",
                serde_json::json!({
                    "video_id": id_for_err,
                    "error": "underrun recovery failed (cache cold)",
                }),
            );
            let _ = ctx.app.emit(
                "audio-recovery",
                serde_json::json!({
                    "position_ms": snapshot_pos_ms,
                    "video_id": &id_for_err,
                    "device_name": None::<String>,
                    "recovery_kind": "underrun_failed",
                }),
            );
            RebuildOutcome::CacheCold
        }
        RebuildOutcome::StreamFatal => {
            // Helper already transitioned state to NoDevice (with transition
            // guard), emitted audio-device-lost once, and cleared active_id.
            // The persistent audio-device-lost toast covers this case; do NOT
            // emit audio-recovery underrun_failed (would create an overlapping
            // transient toast on top of the persistent lost toast).
            RebuildOutcome::StreamFatal
        }
    }
}

/// Swap OutputStream + sink; spawn start_streaming on the system default device.
/// Caller freezes the epoch first. Mirrors the recovery path behavior.
fn rebuild_stream_and_replay(
    ctx: &mut RecoveryContext<'_>,
    replay_id: Option<String>,
    should_replay: bool,
    snapshot_pos_ms: u64,
    snapshot_session: usize,
) -> RebuildOutcome {
    let replay_dur = ctx.duration_ms.load(Ordering::Relaxed);
    if let Some(s) = ctx.sink.take() {
        s.stop();
    }
    drop(ctx._stream.take());
    *ctx.stream_handle = None;
    let new_stream_result = acquire_output_stream();
    let (new_stream, new_stream_handle) = match new_stream_result {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[sunder] FATAL: no audio output device during recovery: {e}");
            // StreamFatal path: transition state Idle/Playing/... → NoDevice with
            // write-guard atomic guard so a concurrent writer cannot interleave.
            // Audio-device-lost fires ONCE on actual transition. active_id cleared.
            // Thread stays alive; next Play triggers attempt_device_recovery.
            let id_for_err = ctx.active_id.clone().unwrap_or_default();
            *ctx.active_id = None;
            let should_emit_lost = {
                let mut guard = ctx.state.write().unwrap();
                let was_no_device = *guard == PlaybackState::NoDevice;
                if !was_no_device {
                    *guard = PlaybackState::NoDevice;
                }
                !was_no_device
            };
            emit_state(
                ctx.app,
                ctx.state,
                ctx.position_ms,
                ctx.duration_ms,
                ctx.volume,
                ctx.speed,
            );
            if should_emit_lost {
                let _ = ctx.app.emit(
                    "audio-device-lost",
                    serde_json::json!({
                        "device_name": None::<String>,
                        "error": e,
                        "video_id": id_for_err,
                    }),
                );
            }
            return RebuildOutcome::StreamFatal;
        }
    };
    *ctx._stream = Some(new_stream);
    *ctx.stream_handle = Some(new_stream_handle);
    ctx.position_ms.store(snapshot_pos_ms, Ordering::Release);
    emit_state(
        ctx.app,
        ctx.state,
        ctx.position_ms,
        ctx.duration_ms,
        ctx.volume,
        ctx.speed,
    );
    if !should_replay {
        drop(ctx._stream.take());
        *ctx.stream_handle = None;
        return RebuildOutcome::ReplayScheduled;
    }
    let Some(id) = replay_id else {
        drop(ctx._stream.take());
        *ctx.stream_handle = None;
        return RebuildOutcome::ReplaySkipped;
    };
    let cache_dir = std::env::temp_dir().join("sunder");
    let expected_path = cache_dir.join(format!("{id}.mp3"));
    let download_path =
        crate::downloads::DownloadManager::dir_for(ctx.app).join(format!("{id}.mp3"));
    if !expected_path.exists() && !download_path.exists() {
        eprintln!("[sunder] rebuild_stream: cache cold for '{id}', skipping replay");
        drop(ctx._stream.take());
        *ctx.stream_handle = None;
        return RebuildOutcome::CacheCold;
    }
    let app_clone = ctx.app.clone();
    let eq_settings_clone = ctx.eq_settings.clone();
    let session_clone = ctx.current_session.clone();
    let tx_in = ctx.tx.clone();
    let tx_for_err = ctx.tx.clone();
    let id_for_thread = id.clone();
    let id_for_err = id.clone();
    let panic_tx = tx_in.clone();
    let panic_video_id = id_for_thread.clone();
    let rebuild_thread = std::thread::Builder::new()
        .name(format!("sunder-rebuild-{snapshot_session}"))
        .spawn(move || {
            // Mirror the Play loader Play loader body semantics at engine.rs:731-775:
            // wrap the body in catch_unwind so an unwind panic in start_streaming
            // (or anything it calls such as EqSource::new, the bufread stdout
            // parser, or rodio decoder internals) converts to the same LoadFailed
            // terminal signal rather than silently killing the worker. The release
            // profile uses panic = "abort" (Cargo.toml:38), so this catch_unwind
            // only fires in debug/unwind builds; the release equivalent is
            // process abort, which is the same outcome as the Play loader.
            let worker_result = catch_unwind(AssertUnwindSafe(|| {
                match start_streaming(
                    &id_for_thread,
                    &tx_in,
                    &eq_settings_clone,
                    &app_clone,
                    &session_clone,
                    snapshot_session,
                    Some(snapshot_pos_ms),
                ) {
                    Ok(source) => {
                        let _ = tx_in.send(AudioCommand::Prepared {
                            session_id: snapshot_session,
                            source,
                            duration_ms: replay_dur,
                            resume_ms: snapshot_pos_ms,
                        });
                    }
                    Err(e) => {
                        // Surface async failure via the same LoadFailed arm the
                        // Play command uses at engine.rs:612-617. The LoadFailed
                        // arm sets state=Idle + active_id=None + emits playback-error.
                        eprintln!("[sunder] rebuild_stream replay failed: {e}");
                        let _ = tx_in.send(AudioCommand::LoadFailed {
                            session_id: snapshot_session,
                            video_id: id_for_thread,
                            error: format!("audio recovery: {e}"),
                        });
                    }
                }
            }));
            if worker_result.is_err() {
                eprintln!("[sunder] rebuild streaming worker panicked for {panic_video_id:?}");
                let _ = panic_tx.send(AudioCommand::LoadFailed {
                    session_id: snapshot_session,
                    video_id: panic_video_id,
                    error: "rebuild streaming worker panicked".to_string(),
                });
            }
        });
    if let Err(e) = rebuild_thread {
        // OS refused the spawn (resource exhaustion). Don't abort the process;
        // surface through the same LoadFailed terminal signal the main loop
        // already handles. The rebuild helper still returns ReplayScheduled so
        // the caller treats the rebuild itself as successful; the LoadFailed
        // arm transitions state=Idle, clears active_id, and emits playback-error.
        eprintln!("[sunder] failed to spawn rebuild loader thread: {e}");
        let _ = tx_for_err.send(AudioCommand::LoadFailed {
            session_id: snapshot_session,
            video_id: id_for_err,
            error: format!("failed to spawn rebuild loader: {e}"),
        });
    }
    RebuildOutcome::ReplayScheduled
}

/// Wraps rebuild_stream_and_replay with NoDevice-aware semantics for the
/// device-recovery flow. Called from the Play arm gate (when state==NoDevice)
/// and from the RetryDevice IPC arm. Mirrors FD-close-on-recovery pattern
/// (patterns.md:205) and the rebuild+replay wrapper at audio-stream-handle-and-timestamp.
///
/// Returns false if opening the replacement device fails.
fn attempt_device_recovery(ctx: &mut RecoveryContext<'_>) -> bool {
    // A loader already owns the pending playback request. A second retry
    // must not replace its output while there is no player to rebuild.
    if ctx.sink.is_none() && ctx.active_id.is_some() {
        return true;
    }
    if matches!(
        ctx.active_fade.as_ref().map(|fade| &fade.action),
        Some(FadeAction::Pause)
    ) {
        *ctx.state.write().unwrap() = PlaybackState::Paused;
    }
    let snapshot_pos_ms = ctx.epoch.pause(Instant::now());
    let snapshot_session = ctx.current_session.load(Ordering::SeqCst);
    let replay_id_owned = ctx.active_id.clone();
    let should_replay = ctx.sink.is_some() && ctx.active_id.is_some();
    *ctx.active_fade = None;
    let outcome = rebuild_stream_and_replay(
        ctx,
        replay_id_owned,
        should_replay,
        snapshot_pos_ms,
        snapshot_session,
    );
    match outcome {
        RebuildOutcome::ReplayScheduled | RebuildOutcome::ReplaySkipped => {
            // The replacement device opened successfully.
            let _ = ctx.app.emit(
                "audio-device-restored",
                serde_json::json!({
                    "device_name": None::<String>,
                }),
            );
            true
        }
        RebuildOutcome::CacheCold => {
            let _ = ctx.tx.send(AudioCommand::LoadFailed {
                session_id: snapshot_session,
                video_id: ctx.active_id.clone().unwrap_or_default(),
                error: "audio recovery failed (cache cold)".into(),
            });
            let _ = ctx.app.emit(
                "audio-device-restored",
                serde_json::json!({
                    "device_name": None::<String>,
                }),
            );
            true
        }
        RebuildOutcome::StreamFatal => {
            // Helper already transitioned state to NoDevice (with the
            // write-guard atomic guard), emitted audio-device-lost once on
            // actual transition, and cleared active_id. No further work.
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn audio_thread(
    tx: std::sync::mpsc::Sender<AudioCommand>,
    rx: std::sync::mpsc::Receiver<AudioCommand>,
    state: Arc<RwLock<PlaybackState>>,
    position_ms: Arc<AtomicU64>,
    duration_ms: Arc<AtomicU64>,
    volume: Arc<RwLock<f32>>,
    speed: Arc<RwLock<f32>>,
    eq_settings: Arc<RwLock<EqSettings>>,
    app: tauri::AppHandle,
    current_session: Arc<AtomicUsize>,
    hwnd: Option<RawHwnd>,
    mut scrobbler: Option<Scrobbler>,
) {
    // OutputStream is a terminal-state resource: only Playing, Loading, and
    // Paused may own it. Idle and NoDevice must keep the owner/handle pair
    // absent so the ALSA PCM is released while the app remains alive.
    let (init_stream, init_handle): (Option<MixerDeviceSink>, Option<Mixer>) = (None, None);
    let mut _stream: Option<MixerDeviceSink> = init_stream;
    let mut stream_handle: Option<Mixer> = init_handle;
    eprintln!("[sunder] audio thread started idle; output will be acquired on Play");
    let mut active_id: Option<String> = None;
    let mut underrun = None;
    let mut last_recovery_at: Option<Instant> = None;
    let mut sink: Option<Player> = None;
    let mut listen = None;
    let check_listen = |scrobbler: &Option<Scrobbler>, listen: &mut Option<Session>| {
        if let (Some(scrobbler), Some(session)) = (scrobbler, listen) {
            scrobbler.submit_if_eligible(session);
        }
    };

    let mut controls = match MediaControls::new(PlatformConfig {
        dbus_name: "sunder",
        display_name: "Sunder",
        hwnd: hwnd.map(|h| h.0),
    }) {
        Ok(mut c) => {
            let tx_clone = tx.clone();
            let app_clone = app.clone();
            let current_session_clone = current_session.clone();
            let _ = c.attach(move |event| {
                match event {
                    MediaControlEvent::Pause => {
                        let _ = tx_clone.send(AudioCommand::Pause);
                    }
                    MediaControlEvent::Play => {
                        let _ = tx_clone.send(AudioCommand::Resume);
                    }
                    MediaControlEvent::Toggle => {
                        // Toggle routes through the frontend so it can update UI state
                        let _ = app_clone.emit("media-toggle", ());
                    }
                    MediaControlEvent::Next => {
                        let _ = app_clone.emit("media-next", ());
                    }
                    MediaControlEvent::Previous => {
                        let _ = app_clone.emit("media-previous", ());
                    }
                    MediaControlEvent::Stop => {
                        let _ = tx_clone.send(AudioCommand::Stop);
                    }
                    MediaControlEvent::Seek(direction) => {
                        let _ = tx_clone.send(AudioCommand::SeekRelative {
                            direction,
                            offset: MEDIA_SEEK_STEP,
                            session_id: current_session_clone.load(Ordering::SeqCst),
                        });
                    }
                    MediaControlEvent::SeekBy(direction, offset) => {
                        let _ = tx_clone.send(AudioCommand::SeekRelative {
                            direction,
                            offset,
                            session_id: current_session_clone.load(Ordering::SeqCst),
                        });
                    }
                    MediaControlEvent::SetPosition(pos) => {
                        let _ = tx_clone.send(AudioCommand::Seek(pos.0.as_secs_f64()));
                    }
                    MediaControlEvent::SetVolume(v) => {
                        let _ = tx_clone.send(AudioCommand::SetVolume(v as f32));
                    }
                    _ => {}
                }
            });
            #[cfg(target_os = "linux")]
            let _ = c.set_volume(*volume.read().unwrap() as f64);
            Some(c)
        }
        Err(_) => None,
    };

    let mut last_mpris_state: Option<PlaybackState> = None;
    let mut last_mpris_pos: u64 = 0;
    let mut last_emit_state: Option<PlaybackState> = None;
    let mut last_emit_pos: u64 = 0;
    let mut last_emit_vol: f32 = 0.0;
    // Rodio's get_pos() is speed-adjusted, while the UI expects media time.
    let mut epoch = PositionEpoch::default();

    let mut active_fade: Option<ActiveFade> = None;

    loop {
        let timeout = if active_fade.is_some() {
            FADE_STEP_MS
        } else {
            50
        };
        let first = rx.recv_timeout(Duration::from_millis(timeout));

        let mut cmds: Vec<AudioCommand> = Vec::new();
        match first {
            Ok(cmd) => {
                cmds.push(cmd);
                while let Ok(more) = rx.try_recv() {
                    cmds.push(more);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }

        for cmd in cmds {
            let cmd = match cmd {
                AudioCommand::SeekRelative {
                    direction,
                    offset,
                    session_id,
                } => {
                    if session_id != current_session.load(Ordering::SeqCst) {
                        continue;
                    }

                    let current_ms = epoch.position_at(Instant::now());
                    let target_ms = relative_seek_target_ms(
                        current_ms,
                        duration_ms.load(Ordering::Relaxed),
                        direction,
                        offset,
                    );
                    AudioCommand::Seek(target_ms as f64 / 1000.0)
                }
                other => other,
            };

            if matches!(
                cmd,
                AudioCommand::Play { .. }
                    | AudioCommand::Stop
                    | AudioCommand::Pause
                    | AudioCommand::Resume
                    | AudioCommand::Seek(_)
                    | AudioCommand::RetryDevice
            ) {
                underrun = None;
            }

            match cmd {
                AudioCommand::Play {
                    video_id,
                    duration_ms: dur,
                    title,
                    artist,
                } => {
                    // NoDevice recovery gate. If the thread is in NoDevice
                    // (audio device disappeared, or never present at startup),
                    // attempt a fresh rebuild before kicking off the normal
                    // Play body. On success fall through; on failure emit
                    // playback-error and skip the rest of this iteration.
                    let mut needs_recovery = false;
                    {
                        let guard = state.read().unwrap();
                        if *guard == PlaybackState::NoDevice {
                            needs_recovery = true;
                        }
                    }
                    if needs_recovery {
                        let mut ctx = RecoveryContext {
                            tx: &tx,
                            state: &state,
                            app: &app,
                            position_ms: &position_ms,
                            duration_ms: &duration_ms,
                            volume: &volume,
                            speed: &speed,
                            current_session: &current_session,
                            eq_settings: &eq_settings,
                            active_id: &mut active_id,
                            sink: &mut sink,
                            _stream: &mut _stream,
                            stream_handle: &mut stream_handle,
                            epoch: &mut epoch,
                            active_fade: &mut active_fade,
                        };
                        if !attempt_device_recovery(&mut ctx) {
                            let _ = app.emit(
                                "playback-error",
                                serde_json::json!({
                                    "video_id": video_id.clone(),
                                    "error": "no audio device",
                                    "kind": "device",
                                }),
                            );
                            emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                            continue;
                        }
                    }
                    // AC3: idle re-acquire gate. After the existing NoDevice
                    // gate above (which calls attempt_device_recovery for the
                    // NoDevice case), the next case is "stopped/idle but no
                    // fatal device loss", i.e. _stream is None because the
                    // user pressed Stop or natural end-of-track fired. Reopen
                    // a fresh OutputStream here so the loader spawn at :750
                    // has a valid paired owner+handle. The order of writes
                    // mirrors the paired invariant at :354-355. On failure we
                    // transition to NoDevice with the write-guard atomic
                    // guard at :325-332 and emit audio-device-lost once.
                    if _stream.is_none() {
                        let st_now = state.read().unwrap().clone();
                        if st_now != PlaybackState::NoDevice {
                            match acquire_output_stream() {
                                Ok((new_stream, new_stream_handle)) => {
                                    _stream = Some(new_stream);
                                    stream_handle = Some(new_stream_handle.clone());
                                }
                                Err(e) => {
                                    let should_emit = {
                                        let mut guard = state.write().unwrap();
                                        let was_no_device = *guard == PlaybackState::NoDevice;
                                        if !was_no_device {
                                            *guard = PlaybackState::NoDevice;
                                        }
                                        !was_no_device
                                    };
                                    emit_state(
                                        &app,
                                        &state,
                                        &position_ms,
                                        &duration_ms,
                                        &volume,
                                        &speed,
                                    );
                                    if should_emit {
                                        let _ = app.emit(
                                            "audio-device-lost",
                                            serde_json::json!({
                                                "device_name": None::<String>,
                                                "error": e.to_string(),
                                                "video_id": video_id.clone(),
                                            }),
                                        );
                                    }
                                    let _ = app.emit(
                                        "playback-error",
                                        serde_json::json!({
                                            "video_id": video_id.clone(),
                                            "error": format!("audio device unavailable: {e}"),
                                            "kind": "device",
                                        }),
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                    active_fade = None;
                    if let Some(s) = sink.take() {
                        let start_vol = s.volume();
                        for i in (0..FADE_STEPS).rev() {
                            s.set_volume(start_vol * (i as f32 / FADE_STEPS as f32));
                            std::thread::sleep(Duration::from_millis(FADE_STEP_MS));
                        }
                        s.stop();
                    }
                    let session_id = current_session.fetch_add(1, Ordering::SeqCst) + 1;
                    check_listen(&scrobbler, &mut listen);
                    listen = scrobbler
                        .as_ref()
                        .and_then(|s| s.session(dur, title, artist));
                    *state.write().unwrap() = PlaybackState::Loading;
                    duration_ms.store(dur, Ordering::Release);
                    position_ms.store(0, Ordering::Release);
                    epoch = PositionEpoch::default();
                    active_id = Some(video_id.clone());
                    emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);

                    let app_clone = app.clone();
                    if stream_handle.is_none() {
                        let _ = app.emit(
                            "playback-error",
                            serde_json::json!({
                                "video_id": video_id.clone(),
                                "error": "audio device unavailable",
                                "kind": "device",
                            }),
                        );
                        emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                        continue;
                    }
                    let eq_settings_clone = eq_settings.clone();
                    let tx_clone = tx.clone();
                    let tx_for_spawn_err = tx.clone();
                    let video_id_clone = video_id.clone();
                    let video_id_for_spawn_err = video_id.clone();
                    let session_clone = current_session.clone();
                    let panic_tx = tx_clone.clone();
                    let panic_video_id = video_id_clone.clone();

                    let loader_thread = std::thread::Builder::new()
                        .name(format!("sunder-loader-{session_id}"))
                        .spawn(move || {
                            let worker_result = catch_unwind(AssertUnwindSafe(|| {
                                // This is the short-lived loader thread, not the
                                // long-lived audio_thread. In unwind builds,
                                // convert a panic into the same terminal signal
                                // as an ordinary start_streaming error.
                                if session_clone.load(Ordering::SeqCst) != session_id {
                                    return;
                                }
                                match start_streaming(
                                    &video_id_clone,
                                    &tx_clone,
                                    &eq_settings_clone,
                                    &app_clone,
                                    &session_clone,
                                    session_id,
                                    None,
                                ) {
                                    Ok(source) => {
                                        let _ = tx_clone.send(AudioCommand::Prepared {
                                            session_id,
                                            source,
                                            duration_ms: dur,
                                            resume_ms: 0,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = tx_clone.send(AudioCommand::LoadFailed {
                                            session_id,
                                            video_id: video_id_clone,
                                            error: e.to_string(),
                                        });
                                    }
                                }
                            }));
                            if worker_result.is_err() {
                                eprintln!(
                                    "[sunder] audio streaming worker panicked for {panic_video_id:?}"
                                );
                                let _ = panic_tx.send(AudioCommand::LoadFailed {
                                    session_id,
                                    video_id: panic_video_id,
                                    error: "audio streaming worker panicked".to_string(),
                                });
                            }
                        });
                    if let Err(e) = loader_thread {
                        // OS refused the spawn (resource exhaustion). Don't
                        // abort; surface through the same LoadFailed terminal
                        // signal the main loop already handles for ordinary
                        // start_streaming failures. Under panic=abort the
                        // closure itself would also abort, so this branch is
                        // the only process-survival path for the spawn failure.
                        eprintln!("[sunder] failed to spawn loader thread: {e}");
                        let _ = tx_for_spawn_err.send(AudioCommand::LoadFailed {
                            session_id,
                            video_id: video_id_for_spawn_err,
                            error: format!("failed to spawn loader: {e}"),
                        });
                    }
                }
                AudioCommand::Prepared {
                    session_id,
                    mut source,
                    duration_ms: dur,
                    resume_ms,
                } => {
                    if session_id == current_session.load(Ordering::SeqCst) {
                        let Some(mixer) = stream_handle.as_ref().filter(|_| _stream.is_some())
                        else {
                            continue;
                        };
                        underrun = None;
                        if let Some(s) = sink.take() {
                            s.stop();
                        }

                        let paused = *state.read().unwrap() == PlaybackState::Paused;
                        let prepared_at = Instant::now();
                        duration_ms.store(dur, Ordering::Release);
                        position_ms.store(resume_ms, Ordering::Release);
                        epoch =
                            PositionEpoch::start(resume_ms, *speed.read().unwrap(), prepared_at);
                        if paused {
                            epoch.pause(prepared_at);
                        }
                        if let Some(session) = &listen {
                            session.meter.set_speed(epoch.speed);
                            source.meter = Some(SampleMeter::new(session.meter.clone()));
                        }
                        sink = Some(attach_prepared_source(mixer, *source, epoch.speed, paused));
                        *state.write().unwrap() = if paused {
                            PlaybackState::Paused
                        } else {
                            PlaybackState::Playing
                        };

                        active_fade = (!paused).then(|| ActiveFade {
                            start_vol: 0.0,
                            target_vol: *volume.read().unwrap(),
                            steps_total: FADE_STEPS,
                            steps_taken: 0,
                            action: FadeAction::SetVolume,
                        });

                        emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                    }
                }
                AudioCommand::Buffering { session_id } => {
                    if session_id == current_session.load(Ordering::SeqCst) {
                        *state.write().unwrap() = PlaybackState::Buffering;
                    }
                }
                AudioCommand::LoadFailed {
                    session_id,
                    video_id,
                    error,
                } => {
                    if session_id == current_session.load(Ordering::SeqCst) {
                        underrun = None;
                        *state.write().unwrap() = PlaybackState::Idle;
                        active_id = None;
                        epoch.pause(Instant::now());
                        drop(_stream.take());
                        stream_handle = None;
                        emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                        let _ = app.emit(
                            "playback-error",
                            serde_json::json!({
                                "video_id": video_id,
                                "error": error,
                                "kind": crate::error::classify_playback_error(&error),
                            }),
                        );
                    }
                }
                AudioCommand::Pause => {
                    if let Some(ref s) = sink {
                        active_fade = Some(ActiveFade {
                            start_vol: s.volume(),
                            target_vol: 0.0,
                            steps_total: FADE_STEPS,
                            steps_taken: 0,
                            action: FadeAction::Pause,
                        });
                    } else {
                        let mut playback = state.write().unwrap();
                        if *playback == PlaybackState::Playing {
                            *playback = PlaybackState::Paused;
                        }
                    }
                }
                AudioCommand::Resume => {
                    if let Some(ref s) = sink {
                        s.play();
                        *state.write().unwrap() = PlaybackState::Playing;
                        // Play can also arrive while playing or while a pause
                        // is fading out. Keep the running epoch in both cases.
                        epoch.resume(Instant::now());
                        emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);

                        active_fade = Some(ActiveFade {
                            start_vol: s.volume(),
                            target_vol: *volume.read().unwrap(),
                            steps_total: FADE_STEPS,
                            steps_taken: 0,
                            action: FadeAction::SetVolume,
                        });
                    } else {
                        let mut playback = state.write().unwrap();
                        if *playback == PlaybackState::Paused {
                            *playback = PlaybackState::Playing;
                        }
                    }
                }
                AudioCommand::Stop => {
                    current_session.fetch_add(1, Ordering::SeqCst);
                    active_fade = None;

                    if let Some(s) = sink.take() {
                        let start_vol = s.volume();
                        for i in (0..FADE_STEPS).rev() {
                            s.set_volume(start_vol * (i as f32 / FADE_STEPS as f32));
                            std::thread::sleep(Duration::from_millis(FADE_STEP_MS));
                        }
                        s.stop();
                    }
                    check_listen(&scrobbler, &mut listen);
                    listen = None;
                    // AC1: drop the cpal OutputStream so the ALSA PCM FD is
                    // released while Sunder is idle. The paired stream_handle
                    // is cleared in lockstep so the next Play re-acquires both
                    // atomically (mirrors the paired write-through at :354-355).
                    drop(_stream.take());
                    stream_handle = None;
                    // AC1: state transitions to Idle so the frontend's
                    // togglePlay (Player.svelte:20) routes the next click to
                    // playTrack rather than the (no-op) resume arm.
                    *state.write().unwrap() = PlaybackState::Idle;
                    active_id = None;
                    epoch = PositionEpoch::default();
                    position_ms.store(0, Ordering::Release);
                    emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                }
                AudioCommand::SetVolume(v) => {
                    *volume.write().unwrap() = v;
                    if let Some(ref s) = sink {
                        // Skip direct update if paused to allow Resume to ramp from 0.0 or current
                        let st = state.read().unwrap().clone();
                        if st != PlaybackState::Paused {
                            if let Some(ref mut f) = active_fade {
                                f.target_vol = v;
                            } else {
                                s.set_volume(v);
                            }
                        }
                    } else {
                        // AC6: volume preference still persists above; sink
                        // is just absent so there is nothing to apply to. The
                        // next Prepared handler at :824-829 will pick up the
                        // stored volume. Log once per command for diagnostics.
                        eprintln!("[sunder] SetVolume({v}) received with no active stream; preference stored for next track");
                    }
                    #[cfg(target_os = "linux")]
                    if let Some(ref mut c) = controls {
                        let _ = c.set_volume(v as f64);
                    }
                    emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                }
                AudioCommand::Seek(secs) => {
                    if let Some(ref s) = sink {
                        // rodio's Speed::try_seek multiplies pos by the speed factor,
                        // so we pre-divide to get the correct source-time seek position.
                        let source_secs = secs.max(0.0);
                        let seek_secs = source_secs / epoch.speed as f64;
                        // try_from_secs_f64 returns Err on NaN, +Inf, or any
                        // value outside Duration's representable range. The
                        // command input is an arbitrary deserialized f64 that
                        // can come from JSON/Tauri IPC, so an out-of-range
                        // value (e.g. 1e300) is reachable. Continue on Err
                        // rather than aborting under panic = "abort".
                        let d = match Duration::try_from_secs_f64(seek_secs) {
                            Ok(d) => d,
                            Err(e) => {
                                eprintln!("[sunder] seek conversion failed: {e}");
                                continue;
                            }
                        };
                        if let Err(e) = s.try_seek(d) {
                            eprintln!("[sunder] seek failed: {e}");
                        } else {
                            let target = (source_secs * 1000.0) as u64;
                            epoch.seek(target, Instant::now());
                            position_ms.store(target, Ordering::Release);
                        }
                    } else {
                        // AC6: no active stream to seek within. The frontend
                        // can issue a Seek before Play (e.g. UI scrubbing the
                        // progress bar of an unloaded track); we silently
                        // ignore it without panicking.
                        eprintln!("[sunder] Seek({secs}) received with no active stream; ignored");
                    }
                }
                AudioCommand::SeekRelative { .. } => {
                    unreachable!("relative seeks are normalized before command dispatch")
                }
                AudioCommand::UpdateMetadata {
                    title,
                    artist,
                    thumbnail,
                    track_id,
                } => {
                    if Some(&track_id) != active_id.as_ref() {
                        continue;
                    }

                    if let Some(ref mut c) = controls {
                        let metadata = MediaMetadata {
                            title: Some(&title),
                            artist: Some(&artist),
                            album: None,
                            cover_url: Some(&thumbnail),
                            duration: Some(Duration::from_millis(
                                duration_ms.load(Ordering::Relaxed),
                            )),
                        };
                        let _ = c.set_metadata(metadata);
                    }

                    // Trigger system notification directly
                    super::art_worker::trigger_notification(&app, &title, &artist);
                }
                AudioCommand::SetRepeat(_mode) => {
                    // Stored for future MPRIS LoopStatus integration
                }
                AudioCommand::SetSpeed(s) => {
                    let clamped = s.clamp(0.25, 3.0);
                    *speed.write().unwrap() = clamped;
                    if let Some(ref sk) = sink {
                        epoch.set_speed(clamped, Instant::now());
                        sk.set_speed(clamped);
                        if let Some(session) = &listen {
                            session.meter.set_speed(clamped);
                        }
                    } else {
                        // AC6: speed preference still persists above; sink
                        // is just absent so there is nothing to apply to. The
                        // next Prepared handler at :828-829 reads *speed and
                        // applies it to the new sink. Log once per command.
                        eprintln!("[sunder] SetSpeed({clamped}) received with no active stream; preference stored for next track");
                    }
                    emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                }
                AudioCommand::RetryDevice => {
                    // IPC-triggered manual retry from the frontend (the
                    // "Retry audio" button on the persistent lost toast).
                    let mut ctx = RecoveryContext {
                        tx: &tx,
                        state: &state,
                        app: &app,
                        position_ms: &position_ms,
                        duration_ms: &duration_ms,
                        volume: &volume,
                        speed: &speed,
                        current_session: &current_session,
                        eq_settings: &eq_settings,
                        active_id: &mut active_id,
                        sink: &mut sink,
                        _stream: &mut _stream,

                        stream_handle: &mut stream_handle,
                        epoch: &mut epoch,
                        active_fade: &mut active_fade,
                    };
                    let _ = attempt_device_recovery(&mut ctx);
                }
                AudioCommand::SetScrobbling { config, env_token } => {
                    // Give the outgoing scrobbler a chance to submit a session
                    // that already qualified, then swap in one built from the
                    // new settings. The in-flight session only holds an Arc to
                    // its meter, so the new scrobbler can still judge it.
                    check_listen(&scrobbler, &mut listen);
                    scrobbler = Scrobbler::new(config, env_token);
                    if scrobbler.is_none() {
                        listen = None;
                    }
                }
            }
        }

        // Step the active fade non-blockingly
        if let Some(ref mut f) = active_fade {
            f.steps_taken += 1;
            let progress = f.steps_taken as f32 / f.steps_total as f32;
            let current_v = f.start_vol + (f.target_vol - f.start_vol) * progress;
            if let Some(ref s) = sink {
                s.set_volume(current_v);
            }
            if f.steps_taken >= f.steps_total {
                match f.action {
                    FadeAction::Pause => {
                        if let Some(ref s) = sink {
                            s.pause();
                        }
                        // The sink keeps playing during the fade. Freeze
                        // progress when the pause is applied to the player.
                        position_ms.store(epoch.pause(Instant::now()), Ordering::Release);
                        *state.write().unwrap() = PlaybackState::Paused;
                        emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
                    }
                    FadeAction::SetVolume => {}
                }
                active_fade = None;
            }
        }

        // Only update MPRIS when playback state or position actually changed
        if let Some(ref mut c) = controls {
            let st = state.read().unwrap().clone();
            let pos = position_ms.load(Ordering::Relaxed);
            let dur = duration_ms.load(Ordering::Relaxed);
            let state_changed = last_mpris_state.as_ref() != Some(&st);
            let pos_changed = pos.abs_diff(last_mpris_pos) > 500; // debounce to 500ms

            if state_changed || pos_changed {
                let progress = if dur > 0 {
                    Some(souvlaki::MediaPosition(Duration::from_millis(pos)))
                } else {
                    None
                };

                match st {
                    PlaybackState::Playing => {
                        let _ = c.set_playback(MediaPlayback::Playing { progress });
                    }
                    PlaybackState::Paused => {
                        let _ = c.set_playback(MediaPlayback::Paused { progress });
                    }
                    PlaybackState::Stopped | PlaybackState::Idle => {
                        let _ = c.set_playback(MediaPlayback::Stopped);
                    }
                    _ => {}
                }

                last_mpris_state = Some(st);
                last_mpris_pos = pos;
            }
        }

        let mut track_ended = false;

        let now = Instant::now();
        let cur_source_ms = epoch.position_at(now);
        position_ms.store(cur_source_ms, Ordering::Release);

        if let Some(ref s) = sink {
            if !s.empty() {
                let dur = duration_ms.load(Ordering::Relaxed);
                // Force completion if position far exceeds reported duration
                // (guards against decoders that don't EOF cleanly)
                if dur > 0
                    && cur_source_ms > dur + 2000
                    && *state.read().unwrap() == PlaybackState::Playing
                {
                    eprintln!(
                        "[sunder] position ({cur_source_ms}ms) exceeded duration ({dur}ms), forcing track end"
                    );
                    track_ended = true;
                }
                // Buffer has samples: any pending underrun grace is stale.
                underrun = None;
            } else {
                // s.empty(): could be natural end-of-track OR mid-track underrun.
                let dur = duration_ms.load(Ordering::Relaxed);
                let st = state.read().unwrap().clone();
                if st == PlaybackState::Playing && dur > 0 && cur_source_ms + 5000 < dur {
                    // Mid-track underrun candidate: sink buffer is empty but
                    // we are at least 5s short of the natural end. Hold for
                    // 2s wall-clock before dispatching recovery.
                    let snapshot = *underrun.get_or_insert(UnderrunSnapshot {
                        started_at: now,
                        position_ms: cur_source_ms,
                    });
                    let cooldown_ok =
                        last_recovery_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
                    if now.duration_since(snapshot.started_at) >= Duration::from_secs(2)
                        && cooldown_ok
                    {
                        active_fade = None;
                        let mut ctx = RecoveryContext {
                            tx: &tx,
                            state: &state,
                            app: &app,
                            position_ms: &position_ms,
                            duration_ms: &duration_ms,
                            volume: &volume,
                            speed: &speed,
                            current_session: &current_session,
                            eq_settings: &eq_settings,
                            active_id: &mut active_id,
                            sink: &mut sink,
                            _stream: &mut _stream,
                            stream_handle: &mut stream_handle,
                            epoch: &mut epoch,
                            active_fade: &mut active_fade,
                        };
                        let outcome = attempt_underrun_recovery(&mut ctx, snapshot);
                        // On StreamFatal: helper already transitioned state
                        // to NoDevice (write-guard atomic guard), emitted
                        // audio-device-lost once, cleared active_id. Thread
                        // stays alive; the next Play triggers
                        // attempt_device_recovery at the NoDevice gate.
                        let _ = outcome;
                        underrun = None;
                        last_recovery_at = Some(Instant::now());
                        // Recovery handles state; do NOT mark track_ended.
                    }
                } else if st == PlaybackState::Playing {
                    // Natural end-of-track (within 5s of duration or unknown dur).
                    underrun = None;
                    eprintln!("[sunder] track finished");
                    track_ended = true;
                } else {
                    // state != Playing: clear grace timer.
                    underrun = None;
                }
            }
        } else {
            // sink is None: nothing to underrun on. Clear grace.
            underrun = None;
        }

        check_listen(&scrobbler, &mut listen);
        if active_id.is_none() || track_ended {
            listen = None;
        }
        if track_ended {
            if let Some(s) = sink.take() {
                s.stop();
            }
            // AC2: natural end-of-track drops the cpal OutputStream so the
            // ALSA PCM FD is released while Sunder is idle. The paired
            // stream_handle is cleared in lockstep so the next Play
            // re-acquires both atomically (mirrors the paired write-through
            // at :354-355). Unconditional (outside the sink's Some-take)
            // so a None-sink still releases the stream defensively.
            drop(_stream.take());
            stream_handle = None;
            active_fade = None;
            *state.write().unwrap() = PlaybackState::Idle;
            active_id = None;
            epoch = PositionEpoch::default();
            position_ms.store(0, Ordering::Release);
            let _ = app.emit("track-finished", ());
        }

        // Only emit when state, position, or volume actually changed (debounce 200ms)
        let cur_state = state.read().unwrap().clone();
        let cur_pos = position_ms.load(Ordering::Relaxed);
        let cur_vol = *volume.read().unwrap();
        let state_changed = last_emit_state.as_ref() != Some(&cur_state);
        let pos_changed = cur_pos.abs_diff(last_emit_pos) > 200;
        let vol_changed = (cur_vol - last_emit_vol).abs() > 0.001;
        if state_changed || pos_changed || vol_changed {
            emit_state(&app, &state, &position_ms, &duration_ms, &volume, &speed);
            last_emit_state = Some(cur_state);
            last_emit_pos = cur_pos;
            last_emit_vol = cur_vol;
        }
    }
}

/// Prune the cache directory to at most `keep` MP3 files (by modification time).
fn cleanup_cache(cache_dir: &std::path::Path, keep: usize) {
    let mut entries: Vec<_> = std::fs::read_dir(cache_dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "mp3")
                .unwrap_or(false)
        })
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((e.path(), modified))
        })
        .collect();

    if entries.len() <= keep {
        return;
    }

    entries.sort_by_key(|e| std::cmp::Reverse(e.1)); // newest first
    for (path, _) in entries.iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

/// Download audio via yt-dlp to a temp MP3 file, then decode with rodio.
/// symphonia 0.5 cannot decode YouTube's M4A containers (SeekError on init),
/// so we let yt-dlp + ffmpeg convert to MP3 which symphonia handles perfectly.
fn start_streaming(
    video_id: &str,
    tx: &std::sync::mpsc::Sender<AudioCommand>,
    eq_settings: &Arc<RwLock<EqSettings>>,
    app: &tauri::AppHandle,
    current_session: &Arc<AtomicUsize>,
    session_id: usize,
    resume_ms: Option<u64>,
) -> Result<Box<PlaybackSource>, crate::error::AppError> {
    let url = format!("https://www.youtube.com/watch?v={video_id}");
    let bin = ytdlp_bin(app);

    let cache_dir = std::env::temp_dir().join("sunder");
    std::fs::create_dir_all(&cache_dir).map_err(crate::error::AppError::Io)?;
    cleanup_cache(&cache_dir, 50);

    let out_template = cache_dir.join(format!("{video_id}.%(ext)s"));
    let expected_path = cache_dir.join(format!("{video_id}.mp3"));

    // Offline-first: a persistently downloaded copy always wins. It never
    // touches the network and is exempt from the LRU temp-cache cleanup.
    let download_path =
        crate::downloads::DownloadManager::dir_for(app).join(format!("{video_id}.mp3"));

    if !download_path.exists() && !expected_path.exists() {
        if resume_ms.is_some() {
            return Err(crate::error::AppError::Audio(
                "recovery source disappeared".into(),
            ));
        }
        // Cold cache path: only here do we mark Buffering + emit progress,
        // so cache-hit swaps don't flicker the buffering spinner (Group K).
        let _ = tx.send(AudioCommand::Buffering { session_id });
        let _ = app.emit(
            "download-progress",
            serde_json::json!({
                "percent": 0.0, "stage": "preparing"
            }),
        );

        let out_path_str = out_template.to_str().unwrap_or_default();
        let base_args: Vec<&str> = vec![
            url.as_str(),
            "--extract-audio",
            "--audio-format",
            "mp3",
            "--audio-quality",
            "2",
            "-o",
            out_path_str,
            "--no-playlist",
            "--newline",
            "--concurrent-fragments",
            "4",
        ];
        let fallback_args: &[&str] = &["--force-ipv4", "--geo-bypass", "--extractor-retries", "3"];
        let mut last_error = String::new();

        for attempt in 0..2u8 {
            if attempt > 0 {
                eprintln!("[sunder] retrying download (attempt {})", attempt + 1);
                for ext in [
                    "mp3",
                    "webm",
                    "m4a",
                    "opus",
                    "part",
                    "webm.part",
                    "m4a.part",
                ] {
                    let _ = std::fs::remove_file(cache_dir.join(format!("{video_id}.{ext}")));
                }
            }

            let mut args = base_args.clone();
            if attempt > 0 {
                args.extend_from_slice(fallback_args);
            }
            // Session cookie source (never persisted): --cookies-from-browser
            // or --cookies <file> when the user set one this session.
            let cookie_args = crate::extraction::cookies::current_args();
            let cookie_refs: Vec<&std::ffi::OsStr> =
                cookie_args.iter().map(std::ffi::OsStr::new).collect();

            let mut child = match Command::new(&bin)
                .no_window()
                .args(&args)
                .args(&cookie_refs)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    return Err(crate::error::AppError::Extraction(format!(
                        "failed to spawn yt-dlp: {e}"
                    )))
                }
            };

            if let Some(stdout) = child.stdout.take() {
                for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(pct) = parse_download_pct(&line) {
                        let _ = app.emit(
                            "download-progress",
                            serde_json::json!({
                                "percent": pct, "stage": "downloading"
                            }),
                        );
                    } else if line.contains("[ExtractAudio]") {
                        let _ = app.emit(
                            "download-progress",
                            serde_json::json!({
                                "percent": 100.0, "stage": "converting"
                            }),
                        );
                    } else if line.contains("[youtube]") || line.contains("[info]") {
                        let _ = app.emit(
                            "download-progress",
                            serde_json::json!({
                                "percent": 0.0, "stage": "extracting"
                            }),
                        );
                    }
                }
            }

            let status = match child.wait() {
                Ok(s) => s,
                Err(e) => {
                    return Err(crate::error::AppError::Extraction(format!(
                        "yt-dlp wait: {e}"
                    )))
                }
            };

            if status.success() && expected_path.exists() {
                last_error.clear();
                break;
            }

            let stderr_out = child
                .stderr
                .take()
                .map(|mut s| {
                    let mut buf = String::new();
                    let _ = s.read_to_string(&mut buf);
                    buf
                })
                .unwrap_or_default();

            last_error = if !stderr_out.is_empty() {
                let trimmed = stderr_out.trim();
                eprintln!(
                    "[sunder] yt-dlp stderr (attempt {}): {}",
                    attempt + 1,
                    trimmed
                );
                format!(
                    "yt-dlp failed ({}): {}",
                    status,
                    trimmed.lines().last().unwrap_or(trimmed)
                )
            } else {
                format!("yt-dlp failed ({})", status)
            };
        }

        if !last_error.is_empty() {
            return Err(crate::error::AppError::Extraction(last_error));
        }

        if !expected_path.exists() {
            return Err(crate::error::AppError::Extraction(format!(
                "yt-dlp produced no output at {}",
                expected_path.display()
            )));
        }
    } else if download_path.exists() {
        eprintln!("[sunder] offline hit: {}", download_path.display());
    } else {
        eprintln!("[sunder] cache hit: {}", expected_path.display());
    }

    // Abort early if the user skipped to another track during download
    if current_session.load(Ordering::SeqCst) != session_id {
        return Err(crate::error::AppError::Audio("session superseded".into()));
    }

    // Prefer the persistent offline copy when present.
    let play_path = if download_path.exists() {
        &download_path
    } else {
        &expected_path
    };

    let file_len = std::fs::metadata(play_path).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "[sunder] audio ready: {} bytes at {}",
        file_len,
        play_path.display()
    );

    let file = std::fs::File::open(play_path).map_err(crate::error::AppError::Io)?;
    let mut decoder = Decoder::builder()
        .with_data(io::BufReader::with_capacity(64 * 1024, file))
        .with_byte_len(file_len)
        .build()
        .map_err(|e| crate::error::AppError::Audio(format!("decoder init failed: {e}")))?;

    seek_for_recovery(&mut decoder, resume_ms.unwrap_or_default())?;
    Ok(Box::new(EqSource::new(decoder, eq_settings.clone())))
}

fn attach_prepared_source(
    mixer: &Mixer,
    source: impl Source + Send + 'static,
    speed: f32,
    paused: bool,
) -> Player {
    // Only the accepted session reaches this point. Configure the empty
    // player before adding the source so its first pull honors pause.
    let player = Player::connect_new(mixer);
    player.set_volume(0.0);
    player.set_speed(speed);
    if paused {
        player.pause();
    }
    player.append(source);
    player
}

fn seek_for_recovery(
    source: &mut impl Source,
    resume_ms: u64,
) -> Result<(), crate::error::AppError> {
    if resume_ms != 0 {
        // The recovery offset is in source time. Seek before Rodio applies
        // playback speed or starts pulling samples from the decoder.
        source
            .try_seek(Duration::from_millis(resume_ms))
            .map_err(|e| crate::error::AppError::Audio(format!("recovery seek failed: {e}")))?;
    }
    Ok(())
}

#[derive(serde::Serialize, Clone)]
struct ProgressPayload {
    position_ms: u64,
    duration_ms: u64,
    state: String,
    volume: f32,
    speed: f32,
}

fn emit_state(
    app: &tauri::AppHandle,
    state: &Arc<RwLock<PlaybackState>>,
    position_ms: &Arc<AtomicU64>,
    duration_ms: &Arc<AtomicU64>,
    volume: &Arc<RwLock<f32>>,
    speed: &Arc<RwLock<f32>>,
) {
    let _ = app.emit(
        "playback-progress",
        ProgressPayload {
            position_ms: position_ms.load(Ordering::Relaxed),
            duration_ms: duration_ms.load(Ordering::Relaxed),
            state: state.read().unwrap().to_string(),
            volume: *volume.read().unwrap(),
            speed: *speed.read().unwrap(),
        },
    );
}

fn parse_download_pct(line: &str) -> Option<f64> {
    let content = line.trim().strip_prefix("[download]")?;
    let pct_end = content.find('%')?;
    content[..pct_end].trim().parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_recovered_audio_at_the_source_offset() {
        let mut source = rodio::buffer::SamplesBuffer::new(
            rodio::ChannelCount::MIN,
            rodio::SampleRate::new(4).unwrap(),
            vec![0.1, 0.2, 0.3, 0.4, 0.5, 0.6],
        );
        seek_for_recovery(&mut source, 0).unwrap();
        assert_eq!(source.next(), Some(0.1));
        seek_for_recovery(&mut source, 1_250).unwrap();
        assert_eq!(source.next(), Some(0.6));
    }

    #[test]
    fn recovery_propagates_unsupported_seek() {
        let mut source = rodio::source::Empty::new();
        assert!(seek_for_recovery(&mut source, 1_250).is_err());
    }

    #[test]
    fn attached_paused_player_waits_before_consuming_recovered_samples() {
        let channels = rodio::ChannelCount::MIN;
        let rate = rodio::SampleRate::new(1000).unwrap();
        let (mixer, mut output) = rodio::mixer::mixer(channels, rate);
        let source = rodio::buffer::SamplesBuffer::new(channels, rate, vec![0.5; 32]);
        let player = attach_prepared_source(&mixer, source, 1.5, true);
        player.set_volume(1.0);

        assert!(output.by_ref().take(128).all(|sample| sample == 0.0));
        assert!(!player.empty());
        player.play();
        assert!(output.by_ref().take(128).any(|sample| sample > 0.0));
    }

    #[test]
    fn resume_during_playback_keeps_the_running_epoch() {
        let start = Instant::now();
        let mut epoch = PositionEpoch::start(45_000, 2.0, start);
        let resume = start + Duration::from_secs(2);

        epoch.resume(resume);
        assert_eq!(epoch.position_at(resume), 49_000);
        assert_eq!(epoch.position_at(resume + Duration::from_secs(1)), 51_000);
    }

    #[test]
    fn pause_holds_position_from_the_end_of_the_fade() {
        let start = Instant::now();
        let mut epoch = PositionEpoch::start(45_000, 1.0, start);
        let pause_requested = start + Duration::from_secs(2);
        let fade_finished = pause_requested + Duration::from_millis(100);

        assert_eq!(epoch.position_at(pause_requested), 47_000);
        assert_eq!(epoch.pause(fade_finished), 47_100);
        let resume = fade_finished + Duration::from_secs(30);
        assert_eq!(epoch.position_at(resume), 47_100);
        epoch.resume(resume);
        assert_eq!(epoch.position_at(resume + Duration::from_secs(1)), 48_100);
    }

    #[test]
    fn seek_and_speed_changes_keep_the_epoch_continuous() {
        let start = Instant::now();
        let mut epoch = PositionEpoch::start(0, 1.0, start);
        let speed_change = start + Duration::from_secs(2);
        epoch.set_speed(2.0, speed_change);
        let pause = speed_change + Duration::from_secs(3);
        assert_eq!(epoch.pause(pause), 8_000);

        epoch.seek(15_000, pause + Duration::from_secs(1));
        epoch.set_speed(0.5, pause + Duration::from_secs(2));
        let resume = pause + Duration::from_secs(3);
        assert_eq!(epoch.position_at(resume), 15_000);
        epoch.resume(resume);
        assert_eq!(epoch.position_at(resume + Duration::from_secs(2)), 16_000);
    }

    #[test]
    fn underrun_recovery_holds_onset_position_even_if_speed_changes() {
        let start = Instant::now();
        let started_at = start + Duration::from_secs(1);
        let prepared = start + Duration::from_secs(4);
        for speed in [None, Some(0.5), Some(3.0)] {
            let mut epoch = PositionEpoch::start(10_000, 2.0, start);
            let snapshot = UnderrunSnapshot {
                started_at,
                position_ms: epoch.position_at(started_at),
            };
            if let Some(speed) = speed {
                epoch.set_speed(speed, started_at + Duration::from_millis(750));
                assert_eq!(epoch.position_at(started_at), 13_500);
            }
            assert_eq!(snapshot.freeze(&mut epoch), 12_000);
            assert_eq!(epoch.position_at(prepared), 12_000);
            epoch.resume(prepared);
            assert_eq!(
                epoch.position_at(prepared + Duration::from_secs(1)),
                12_000 + (speed.unwrap_or(2.0) * 1000.0) as u64,
            );
        }
        assert_eq!(PositionEpoch::default().position_at(prepared), 0);
    }

    #[test]
    fn relative_seek_moves_forward_within_known_duration() {
        assert_eq!(
            relative_seek_target_ms(
                30_000,
                60_000,
                SeekDirection::Forward,
                Duration::from_secs(5),
            ),
            35_000
        );
    }

    #[test]
    fn relative_seek_clamps_forward_to_known_duration() {
        assert_eq!(
            relative_seek_target_ms(
                58_000,
                60_000,
                SeekDirection::Forward,
                Duration::from_secs(5),
            ),
            60_000
        );
    }

    #[test]
    fn relative_seek_does_not_clamp_forward_when_duration_is_unknown() {
        assert_eq!(
            relative_seek_target_ms(58_000, 0, SeekDirection::Forward, Duration::from_secs(5)),
            63_000
        );
    }

    #[test]
    fn relative_seek_moves_backward_and_clamps_to_zero() {
        assert_eq!(
            relative_seek_target_ms(
                30_000,
                60_000,
                SeekDirection::Backward,
                Duration::from_secs(5),
            ),
            25_000
        );
        assert_eq!(
            relative_seek_target_ms(
                2_000,
                60_000,
                SeekDirection::Backward,
                Duration::from_secs(5),
            ),
            0
        );
    }

    #[test]
    fn relative_seek_uses_saturating_arithmetic_for_large_offsets() {
        let maximum_offset = Duration::new(u64::MAX, 999_999_999);

        assert_eq!(
            relative_seek_target_ms(1, 0, SeekDirection::Forward, maximum_offset),
            u64::MAX
        );
        assert_eq!(
            relative_seek_target_ms(1, 0, SeekDirection::Backward, maximum_offset),
            0
        );
    }
}
