<script lang="ts">
  import { onMount } from "svelte";
  import { config, type ScrobblingConfig } from "../state/config.svelte";
  import { player } from "../state/player.svelte";
  import { cookies, COOKIE_SOURCES, isCookieSource, type CookieSourceValue } from "../state/cookies.svelte";
  import { toastState } from "../state/toast.svelte";
  import { nav } from "../state/nav.svelte";
  import {
    setSpeed, setRepeatMode, setEqEnabled, setCookieSource, pickCookiesTxt,
    checkForUpdates, getDownloadsSize, getDownloads, type UpdateInfo,
  } from "../ipc/bridge";
  import { getVersion } from "@tauri-apps/api/app";
  import { tooltip } from "../util/tooltip.svelte";
  import Toggle from "./Toggle.svelte";
  import Segmented from "./Segmented.svelte";
  import Stepper from "./Stepper.svelte";
  import ListSelect from "./ListSelect.svelte";

  const speeds = [0.75, 1, 1.25, 1.5, 2];
  const repeats: { value: "off" | "queue" | "track"; label: string }[] = [
    { value: "off", label: "Off" },
    { value: "queue", label: "Queue" },
    { value: "track", label: "Track" },
  ];

  const speedOptions = speeds.map((s) => ({ value: s, label: `${s}x` }));

  let version = $state("");
  let update = $state<UpdateInfo | null>(null);
  let checking = $state(false);
  let downloadsSize = $state(0);
  let downloadCount = $state(0);

  let scrobbleToken = $state("");
  let tokenSaveGeneration = 0;
  /** Eye toggle state. Purely visual - the value never changes. */
  let revealToken = $state(false);

  /**
   * Key of the row that should flash to confirm a save landed. Cleared on a
   * timer so the accent pulse is a one-shot, never a persistent highlight.
   */
  let flashing = $state<string | null>(null);
  let flashTimer: ReturnType<typeof setTimeout> | null = null;

  function flash(key: string) {
    if (flashTimer) clearTimeout(flashTimer);
    flashing = key;
    flashTimer = setTimeout(() => (flashing = null), 300);
  }

  onMount(() => {
    getVersion().then((v) => (version = v)).catch(() => {});
    getDownloadsSize().then((b) => (downloadsSize = b)).catch(() => {});
    getDownloads().then((t) => (downloadCount = t.length)).catch(() => {});
    // Seed the field with the mask the backend hands back in place of a stored
    // token. Saving it unchanged leaves the stored token alone.
    scrobbleToken = config.current.scrobbling.listenbrainz_token ?? "";
    return () => {
      tokenSaveGeneration++;
      if (flashTimer) clearTimeout(flashTimer);
    };
  });

  async function chooseSpeed(speed: number) {
    player.speed = speed;
    config.update({ playback_speed: speed });
    try { await setSpeed(speed); } catch (e) { console.error("set speed:", e); }
  }

  async function chooseRepeat(mode: "off" | "queue" | "track") {
    player.repeatMode = mode;
    config.update({ repeat_mode: mode });
    try { await setRepeatMode(mode); } catch (e) { console.error("set repeat:", e); }
  }

  async function toggleEq() {
    player.eqEnabled = !player.eqEnabled;
    config.update({ eq_enabled: player.eqEnabled });
    try { await setEqEnabled(player.eqEnabled); } catch (e) { console.error("set eq:", e); }
  }

  function patchScrobbling(scrobbling: Partial<ScrobblingConfig>) {
    config.update({ scrobbling });
  }

  function saveToken() {
    const input = scrobbleToken;
    const generation = ++tokenSaveGeneration;
    config.update({ scrobbling: { listenbrainz_token: input } }, () => {
      if (generation !== tokenSaveGeneration) return;
      if (scrobbleToken === input) {
        scrobbleToken = config.current.scrobbling.listenbrainz_token ?? "";
        revealToken = false;
      }
      toastState.add(input.trim() ? "Scrobbling settings saved" : "Token cleared", "info");
      flash("token");
    });
  }

  function clearToken() {
    scrobbleToken = "";
    saveToken();
  }

  async function applyCookieSource() {
    if (!cookies.beginApply()) return;
    try {
      await setCookieSource(cookies.selected);
      cookies.finishApply(cookies.selected);
      toastState.add("Cookie source applied for this session", "info");
      flash("cookies");
    } catch (e) {
      cookies.failApply(String(e));
    }
  }

  async function browseCookies() {
    try {
      const path = await pickCookiesTxt();
      if (!path) return;
      cookies.selected = path;
    } catch (e) {
      cookies.failApply(String(e));
    }
  }

  async function runUpdateCheck() {
    checking = true;
    try {
      update = await checkForUpdates();
    } catch (e) {
      console.error("update check:", e);
    } finally {
      checking = false;
    }
  }

  function formatSize(bytes: number): string {
    if (!bytes) return "0 MB";
    const mb = bytes / (1024 * 1024);
    return mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${mb.toFixed(1)} MB`;
  }

  let cookieLabel = $derived(
    COOKIE_SOURCES.find((s) => s.value === cookies.selected)?.label ?? "Custom cookies.txt",
  );

  /**
   * Options for the custom listbox. Mirrors the old <select>: the known
   * sources, plus the current value when it is a browsed file path.
   */
  let cookieOptions = $derived(
    COOKIE_SOURCES.map((s) => ({ value: s.value as string, label: s.label })).concat(
      isCookieSource(cookies.selected)
        ? []
        : [{ value: cookies.selected, label: "cookies.txt" }],
    ),
  );

  function setCookieSelected(v: string | number) {
    cookies.selected = String(v) as CookieSourceValue;
  }
</script>

<div class="settings">
  <header class="settings-head">
    <h2 class="settings-title">Settings</h2>
    <p class="settings-sub">Everything Sunder remembers between launches lives here.</p>
  </header>

  <!-- Playback -->
  <section class="card" style="--i: 0">
    <h3 class="card-title">Playback</h3>

    <div class="row">
      <div class="row-label">
        <span class="label">Playback speed</span>
        <span class="hint">Applies immediately to whatever is playing.</span>
      </div>
      <Segmented
        options={speedOptions}
        value={player.speed}
        onchange={(v) => chooseSpeed(Number(v))}
        label="Playback speed"
      />
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">Repeat</span>
        <span class="hint">What happens when the queue runs out.</span>
      </div>
      <Segmented
        options={repeats as { value: string; label: string }[]}
        value={player.repeatMode}
        onchange={(v) => chooseRepeat(v as "off" | "queue" | "track")}
        label="Repeat mode"
      />
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">Equalizer</span>
        <span class="hint">Ten band EQ, saved with your settings.</span>
      </div>
      <div class="row-actions">
        <button class="ghost" onclick={() => { player.showEq = true; }}>Open EQ</button>
        <Toggle
          checked={player.eqEnabled}
          onchange={toggleEq}
          label="Toggle equalizer"
          tip={player.eqEnabled ? "Equalizer on" : "Equalizer off"}
        />
      </div>
    </div>
  </section>

  <!-- Notifications and presence -->
  <section class="card" style="--i: 1">
    <h3 class="card-title">Desktop integration</h3>

    <div class="row">
      <div class="row-label">
        <span class="label">Track notifications</span>
        <span class="hint">A desktop notification when a new track starts.</span>
      </div>
      <Toggle
        checked={config.current.notifications_enabled}
        onchange={() => config.toggle("notifications_enabled")}
        label="Toggle notifications"
      />
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">Discord presence</span>
        <span class="hint">Shows the current track on your Discord profile.</span>
      </div>
      <Toggle
        checked={config.current.discord_rpc_enabled}
        onchange={() => config.toggle("discord_rpc_enabled")}
        label="Toggle Discord presence"
      />
    </div>
  </section>

  <!-- Scrobbling -->
  <section class="card" style="--i: 2">
    <h3 class="card-title">
      Scrobbling
      <span class="pill" class:pill-on={config.current.scrobbling.enabled}>optional</span>
    </h3>

    <div class="row">
      <div class="row-label">
        <span class="label">Enable scrobbling</span>
        <span class="hint">Off by default. Nothing is ever sent unless you turn this on.</span>
      </div>
      <Toggle
        checked={config.current.scrobbling.enabled}
        onchange={() => patchScrobbling({ enabled: !config.current.scrobbling.enabled })}
        label="Toggle scrobbling"
      />
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">ListenBrainz</span>
        <span class="hint">Submit listens to listenbrainz.org.</span>
      </div>
      <Toggle
        checked={config.current.scrobbling.listenbrainz_enabled}
        onchange={() => patchScrobbling({ listenbrainz_enabled: !config.current.scrobbling.listenbrainz_enabled })}
        label="Toggle ListenBrainz"
      />
    </div>

    <div class="row stacked" class:flash={flashing === "token"}>
      <div class="row-label">
        <span class="label">ListenBrainz token</span>
        <span class="hint">
          Saved in plain text in config.json. SUNDER_LISTENBRAINZ_TOKEN overrides
          the saved token even if you clear it here.
        </span>
      </div>
      <div class="token-row">
        <div class="token-field">
          <input
            class="text-input"
            type={revealToken ? "text" : "password"}
            bind:value={scrobbleToken}
            placeholder="paste your token"
            aria-label="ListenBrainz token"
            autocomplete="off"
            spellcheck="false"
          />
          <button
            class="eye"
            class:revealed={revealToken}
            type="button"
            aria-label={revealToken ? "Hide token" : "Show token"}
            aria-pressed={revealToken}
            onclick={() => (revealToken = !revealToken)}
          >
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path class="eye-outline" d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7-10-7-10-7z" />
              <circle class="eye-pupil" cx="12" cy="12" r="3" />
              <line class="eye-slash" x1="4" y1="20" x2="20" y2="4" />
            </svg>
          </button>
        </div>
        <button class="ghost" onclick={saveToken}>Save</button>
        <button class="ghost subtle" onclick={clearToken}>Clear</button>
      </div>
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">Scrobble threshold</span>
        <span class="hint">
          A listen counts at {config.current.scrobbling.threshold_percent}% of the track
          or {Math.round(config.current.scrobbling.threshold_seconds / 60)} minutes,
          whichever comes first.
        </span>
      </div>
      <div class="row-actions">
        <Stepper
          value={config.current.scrobbling.threshold_percent}
          min={1}
          max={100}
          suffix="%"
          label="Threshold percent"
          onchange={(v) => patchScrobbling({ threshold_percent: v })}
        />
        <Stepper
          value={config.current.scrobbling.threshold_seconds}
          min={1}
          max={86400}
          suffix="s"
          label="Threshold seconds"
          onchange={(v) => patchScrobbling({ threshold_seconds: v })}
        />
      </div>
    </div>

    <div class="row">
      <div class="row-label">
        <span class="label">Minimum track length</span>
        <span class="hint">Shorter tracks are never scrobbled.</span>
      </div>
      <Stepper
        value={config.current.scrobbling.minimum_track_duration_seconds}
        min={1}
        max={86400}
        suffix="s"
        label="Minimum track duration seconds"
        onchange={(v) => patchScrobbling({ minimum_track_duration_seconds: v })}
      />
    </div>
  </section>

  <!-- YouTube cookies, session only -->
  <section class="card" style="--i: 3">
    <h3 class="card-title">
      YouTube cookies
      <span class="pill">this session only</span>
    </h3>
    <p class="card-note">
      Only needed when YouTube answers with a bot check. The choice is never written
      to disk and resets when Sunder restarts, and only the source is ever handed to
      yt-dlp, never the cookies themselves.
    </p>

    <div class="row stacked" class:flash={flashing === "cookies"}>
      <div class="cookie-row">
        <ListSelect
          options={cookieOptions}
          value={cookies.selected}
          onchange={setCookieSelected}
          label="Cookie source"
        />
        <button class="ghost" onclick={browseCookies}>Choose file</button>
        <button
          class="primary"
          onclick={applyCookieSource}
          disabled={cookies.applying}
        >{cookies.applying ? "Applying" : "Apply"}</button>
      </div>
      {#if cookies.applyError}
        <p class="error" role="alert">{cookies.applyError}</p>
      {/if}
      <p class="hint">
        Current: {cookies.applied === null ? "not set" : cookieLabel}
      </p>
    </div>
  </section>

  <!-- Storage -->
  <section class="card" style="--i: 4">
    <h3 class="card-title">Storage</h3>
    <div class="row">
      <div class="row-label">
        <span class="label">Offline downloads</span>
        <span class="hint">{downloadCount} tracks, {formatSize(downloadsSize)} on disk.</span>
      </div>
      <button class="ghost" onclick={() => { nav.activeTab = "downloads"; }}>Manage</button>
    </div>
  </section>

  <!-- About -->
  <section class="card" style="--i: 5">
    <h3 class="card-title">About</h3>
    <div class="row">
      <div class="row-label">
        <span class="label">Sunder {version}</span>
        <span class="hint">A native YouTube music player.</span>
      </div>
      <div class="row-actions">
        {#if update?.available && update.version && update.url}
          <a class="primary link-btn" href={update.url} target="_blank" rel="noreferrer">
            {update.version} available
          </a>
        {:else}
          <button class="ghost" onclick={runUpdateCheck} disabled={checking}>
            {checking ? "Checking" : update ? "Up to date" : "Check for updates"}
          </button>
        {/if}
      </div>
    </div>
  </section>
</div>

<style>
  .settings {
    display: flex;
    flex-direction: column;
    gap: 14px;
    max-width: 760px;
    animation: viewEnter 350ms var(--ease-out-expo);
  }

  .settings-head { padding: 0 4px 2px; }

  .settings-title {
    font-size: 1.35rem;
    color: var(--text-primary);
    margin: 0;
  }

  .settings-sub {
    margin: 2px 0 0;
    font-size: 0.82rem;
    color: var(--text-muted);
  }

  .card {
    position: relative;
    background-color: var(--bg-surface);
    border: 1px solid var(--bg-elevated);
    border-radius: var(--radius-lg);
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    /* Raised panel. Shadow and fill only: the border and padding above are
       untouched, so every row inside keeps the exact box it had before. */
    /* Stagger in on mount only. Capped at 5 so deep sections are not slow,
       and `backwards` keeps them hidden through the delay. */
    animation: itemSlideUp 340ms var(--ease-out-expo) backwards;
    animation-delay: calc(min(var(--i, 0), 5) * 34ms);
  }

  .card-title {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 0.78rem;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--text-secondary);
    margin: 0 0 8px;
  }

  .card-note {
    margin: 0 0 10px;
    font-size: 0.8rem;
    line-height: 1.5;
    color: var(--text-muted);
  }

  .row {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 10px 0;
    border-top: 1px solid var(--bg-elevated);
  }

  .row:first-of-type { border-top: none; }

  /* Hover highlight: an absolutely-positioned wash that fades in. The row's
     box never changes, so the label/hint pair cannot move. */
  .row::before {
    content: "";
    position: absolute;
    inset: 2px -8px;
    border-radius: var(--radius);
    background: var(--bg-elevated);
    opacity: 0;
    transition: opacity 180ms ease;
    pointer-events: none;
  }

  .row:hover::before { opacity: 0.55; }

  /* Keep content above the wash. */
  .row > * { position: relative; }

  /* Save confirmation: brief accent wash on the row that was committed. */
  .row.flash::before {
    animation: rowFlash 300ms var(--ease-out-expo);
  }

  @keyframes rowFlash {
    0% { opacity: 0; background: var(--accent-dim); }
    35% { opacity: 0.38; background: var(--accent-dim); }
    100% { opacity: 0; background: var(--accent-dim); }
  }

  .row.stacked {
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
  }

  .row-label {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .label {
    font-size: 0.88rem;
    color: var(--text-primary);
  }

  .hint {
    font-size: 0.75rem;
    line-height: 1.45;
    color: var(--text-muted);
  }

  .row-actions {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .pill {
    font-size: 0.62rem;
    text-transform: none;
    letter-spacing: 0.02em;
    font-weight: 500;
    color: var(--text-muted);
    background: var(--bg-overlay);
    border-radius: 999px;
    padding: 2px 7px;
    transition: color 220ms ease, background 220ms ease;
  }

  .pill-on {
    color: var(--accent);
    background: color-mix(in srgb, var(--accent) 14%, transparent);
  }

  .ghost, .primary {
    font-size: 0.78rem;
    padding: 6px 12px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    text-decoration: none;
    display: inline-flex;
    align-items: center;
    /* Transform carries the lift/press; colour transitions stay short. */
    transition:
      background 150ms ease,
      color 150ms ease,
      border-color 150ms ease,
      transform 160ms var(--ease-spring),
      box-shadow 160ms ease;
    will-change: transform;
    /* Buttons at rest read raised. Depth is a soft key on the card. */
  }

  .ghost {
    background: transparent;
    border: 1px solid var(--bg-overlay);
    color: var(--text-secondary);
  }

  .ghost:hover {
    color: var(--text-primary);
    border-color: var(--accent-dim);
    transform: translateY(-1px);
  }

  /* Hover on a solid button keeps the raised fill; the colour change carries
     the feedback so the light does not flicker on every pointer pass. */

  .ghost.subtle { color: var(--text-muted); }

  .primary {
    background: var(--accent-dim);
    border: 1px solid var(--accent-dim);
    color: var(--bg-base);
    font-weight: 600;
  }

  .primary:hover {
    background: var(--accent);
    border-color: var(--accent);
    transform: translateY(-1px);
  }

  .ghost:active, .primary:active {
    transform: scale(0.97);
    /* Pressed: the light inverts. Raised fill -> inset fill, raised shadow ->
       inset shadow. Shadow and gradient only, no size change. */
  }

  /* One focus language: 2px accent outline, 2px offset, same as QueueView. */
  .ghost:focus-visible, .primary:focus-visible, .link-btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .primary:disabled, .ghost:disabled {
    opacity: 0.5;
    cursor: default;
    transform: none;
  }

  /* The update link gets the button motion language: same lift, press and
     focus ring, since it is an action dressed as a button. */
  .link-btn { border: 1px solid var(--accent-dim); }

  .token-row, .cookie-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  /* Field wrapper so the eye sits INSIDE the field and the focus ring wraps
     the whole control. */
  .token-field {
    position: relative;
    display: flex;
    align-items: center;
    flex: 1;
    min-width: 0;
    background-color: var(--bg-base);
    border: 1px solid var(--bg-overlay);
    border-radius: var(--radius-sm);
    /* A text field: recessed. Shadow only, border and padding untouched. */
    transition: border-color 160ms ease, box-shadow 160ms ease;
  }

  .token-field:hover { border-color: var(--bg-overlay); }

  /* The field is the visible control, so it carries the focus ring for its
     INPUT only: 2px accent outline, 2px offset, same language as everything
     else. The old 16%-alpha glow was too weak to be a real indicator.

     :has(input:focus-visible), NOT :focus-within. The eye button also lives
     inside this field, so :focus-within painted the field ring AND the eye's
     own ring at the same time - two nested amber outlines on one control,
     which is exactly the double outline the taste guardrail forbids. Scoping
     to the input means the eye keeps its own ring and the field stays quiet. */
  .token-field:has(input:focus-visible) {
    border-color: var(--accent-dim);
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .text-input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    color: var(--text-primary);
    font-size: 0.8rem;
    padding: 7px 10px;
  }

  .eye {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 26px;
    margin-right: 3px;
    border-radius: var(--radius-sm);
    color: var(--text-muted);
    flex-shrink: 0;
    transition: color 150ms ease, background 150ms ease, transform 150ms var(--ease-spring), box-shadow 150ms ease;
  }

  .eye:hover { color: var(--text-primary); background: var(--bg-elevated); }
  .eye:active { transform: scale(0.92); }

  .eye:focus-visible {
    outline: 2px solid var(--accent);
    /* The eye sits INSIDE the recessed token field, 3px from its right edge.
       offset 0 keeps the ring fully inside the field so the field's own
       focus-within treatment and this ring never overlap. */
    outline-offset: 0;
    border-radius: var(--radius-sm);
  }

  .eye svg {
    width: 15px;
    height: 15px;
    stroke: currentColor;
    stroke-width: 1.9;
    fill: none;
    stroke-linecap: round;
    stroke-linejoin: round;
    overflow: visible;
  }

  .eye .eye-pupil {
    transition: opacity 180ms ease, transform 180ms var(--ease-spring);
    transform-origin: center;
  }

  /* Hidden state: the slash is drawn, the pupil shrinks away. */
  .eye .eye-slash {
    stroke-dasharray: 24;
    stroke-dashoffset: 0;
    transition: stroke-dashoffset 200ms var(--ease-out-expo);
  }

  .eye.revealed .eye-slash { stroke-dashoffset: 24; }

  .eye.revealed .eye-pupil { transform: scale(1); opacity: 1; }
  .eye:not(.revealed) .eye-pupil { transform: scale(0.55); opacity: 0; }

  .error {
    margin: 0;
    font-size: 0.75rem;
    color: var(--error);
  }

  @media (prefers-reduced-motion: reduce) {
    .settings, .card, .pill { animation: none; }
    .row::before, .ghost, .primary, .link-btn, .eye, .token-field, .pill,
    .eye .eye-pupil, .eye .eye-slash {
      transition: none;
    }
    .ghost:hover, .primary:hover, .ghost:active, .primary:active,
    .eye:active {
      transform: none;
    }
    .row.flash::before { animation: none; }
  }
</style>