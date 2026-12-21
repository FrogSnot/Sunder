<script lang="ts">
  /**
   * Segmented - radio-style control with a single sliding indicator that
   * MORPHS between positions rather than the active background swapping.
   *
   * Implementation: one absolutely-positioned pill is moved with transform and
   * sized with width; both are driven from measured button rects so the pill
   * tracks the real layout (labels differ in width: "Off"/"Queue"/"Track").
   * Width animation is a layout-ish property, so it is driven only on the pill
   * which is absolutely positioned - the buttons themselves never move.
   */
  interface Option {
    value: string | number;
    label: string;
  }

  interface Props {
    options: Option[];
    value: string | number;
    onchange: (value: string | number) => void;
    /** Accessible group name, e.g. "Playback speed". */
    label: string;
  }

  let { options, value, onchange, label }: Props = $props();

  let hostEl = $state<HTMLElement | null>(null);
  let pillX = $state(0);
  let pillW = $state(0);
  /** Suppress the morph on the very first paint (no slide-in from 0,0). */
  let ready = $state(false);

  /**
   * -1 when the current value matches no option. The old markup showed NO
   * active segment in that case, so keep that rather than silently
   * highlighting the first one.
   */
  let selectedIndex = $derived(options.findIndex((o) => o.value === value));
  /** Index used for keyboard start / roving tabindex when nothing matches. */
  let focusIndex = $derived(selectedIndex < 0 ? 0 : selectedIndex);

  /** Position the pill under the selected button. Read-only layout pass. */
  function syncPill() {
    const host = hostEl;
    if (!host) return;
    const buttons = host.querySelectorAll<HTMLElement>(".seg");
    const target = selectedIndex >= 0 ? buttons[selectedIndex] : undefined;
    if (!target) {
      // No selection: collapse the pill instead of parking it on option 0.
      pillW = 0;
      return;
    }
    pillX = target.offsetLeft;
    pillW = target.offsetWidth;
  }

  // Re-measure whenever the selection or the option set changes.
  $effect(() => {
    // Touch the reactive inputs so the effect re-runs on change.
    void selectedIndex;
    void options.length;
    syncPill();
  });

  $effect(() => {
    // Enable morphing only after the first measurement has been painted.
    if (pillW > 0 && !ready) requestAnimationFrame(() => (ready = true));
  });

  $effect(() => {
    if (!hostEl) return;
    const ro = new ResizeObserver(() => syncPill());
    ro.observe(hostEl);
    return () => ro.disconnect();
  });

  function commit(next: string | number) {
    if (next === value) return;
    onchange(next);
  }

  function onKeydown(e: KeyboardEvent) {
    const last = options.length - 1;
    let next = focusIndex;
    switch (e.key) {
      case "ArrowRight":
      case "ArrowDown":
        next = Math.min(last, focusIndex + 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        next = Math.max(0, focusIndex - 1);
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = last;
        break;
      default:
        return;
    }
    e.preventDefault();
    commit(options[next].value);
    // Keep focus on the newly selected segment for continued arrow use.
    const host = hostEl;
    if (host) {
      host.querySelectorAll<HTMLElement>(".seg")[next]?.focus();
    }
  }
</script>

<div class="segmented" role="radiogroup" aria-label={label} bind:this={hostEl}>
  <span
    class="pill"
    class:ready
    style="transform: translateX({pillX}px); width: {pillW}px; opacity: {pillW > 0 ? 1 : 0}"
    aria-hidden="true"
  ></span>
  {#each options as opt, i (opt.value)}
    <button
      class="seg"
      class:active={i === selectedIndex}
      role="radio"
      aria-checked={i === selectedIndex}
      tabindex={i === focusIndex ? 0 : -1}
      onclick={() => commit(opt.value)}
      onkeydown={onKeydown}
    >{opt.label}</button>
  {/each}
</div>

<style>
  .segmented {
    position: relative;
    display: flex;
    gap: 2px;
    background-color: var(--bg-base);
    border-radius: var(--radius);
    padding: 2px;
    flex-shrink: 0;
    /* Raised track, inset active pill: the classic segmented-control idiom,
       one hard rule from the mapping block in app.css. */
  }

  /* The sliding indicator. Sits under the labels, never intercepts clicks.
     Inset, so the selection reads as pressed into the track. */
  .pill {
    position: absolute;
    top: 2px;
    left: 0;
    height: calc(100% - 4px);
    border-radius: var(--radius-sm);
    background-color: var(--accent-dim);
    /* NO fill gradient on this pill, deliberately. The label is #121212 on
       #a07810, which is 4.63:1 - already only just AA - and any darkening
       ramp over the amber drops it to 4.27:1, i.e. below AA. Contrast is a
       hard rule and the fill is not, so the pill keeps its flat fill and
       gets its material read from the edges instead: a hairline specular on
       the TOP edge only plus a dark inner socket (specular detail 2 of 3). */
    pointer-events: none;
    z-index: 0;
    will-change: transform, width;
  }

  /* Only animate after the first measurement, so nothing flies in on mount. */
  .pill.ready {
    transition:
      transform 260ms var(--ease-spring),
      width 260ms var(--ease-spring);
  }

  .seg {
    position: relative;
    z-index: 1;
    border: none;
    background: transparent;
    color: var(--text-secondary);
    font-size: 0.75rem;
    padding: 5px 10px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    transition: color 150ms ease;
    min-width: 34px;
  }

  .seg:hover { color: var(--text-primary); }

  .seg.active {
    color: var(--bg-base);
    font-weight: 600;
  }

  /* Pressing a segment that is NOT selected: a shallow socket appears under
     the label, so the control answers before the pill has travelled. The pill
  /* Same focus language as the rest of the app. offset 1px, not 2: the segs
     sit 2px apart inside the track, and a 2px offset would put neighbouring
     rings in contact with each other. */
  .seg:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  @media (prefers-reduced-motion: reduce) {
    .pill.ready, .seg { transition: none; }
  }
</style>