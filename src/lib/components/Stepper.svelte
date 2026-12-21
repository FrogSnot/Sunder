<script lang="ts">
  import { untrack } from "svelte";
  /**
   * Stepper - numeric field with minus / value / plus, hold-to-repeat and
   * keyboard arrow support.
   *
   * The value stays EDITABLE (typed) rather than read-only: these ranges are
   * 1..86400, and typing 86400 one increment at a time would be miserable.
   * Typed input is clamped to [min, max] on commit, so it can never produce an
   * out-of-range value or NaN - which is stricter than the native number input
   * it replaces (min/max there are advisory only).
   *
   * The value MORPHS on change: a short scale/opacity pop, GPU-only.
   */
  interface Props {
    value: number;
    min: number;
    max: number;
    step?: number;
    onchange: (value: number) => void;
    label: string;
    /** Short unit shown after the field, e.g. "%" or "s". */
    suffix?: string;
  }

  let { value, min, max, step = 1, onchange, label, suffix }: Props = $props();

  const HOLD_DELAY_MS = 380; // wait before hold-to-repeat kicks in
  const REPEAT_MS = 70; // then this often

  let fieldEl = $state<HTMLInputElement | null>(null);
  let morphing = $state(false);

  /**
   * Optimistic local value. The parent persists through config.update(), whose
   * in-memory assignment lands only AFTER the async backend round-trip - so a
   * purely prop-driven field shows nothing for a frame (or forever, if the
   * save fails). Rendering our own value immediately keeps the control
   * responsive and still converges on the prop when it catches up.
   */
  // untrack: these deliberately seed from the prop ONCE; the $effect below
  // picks up later prop changes. Without untrack Svelte warns that a reactive
  // value is being read outside a reactive context.
  let display = $state(untrack(() => value));
  let lastProp = untrack(() => value);

  $effect(() => {
    // Adopt the prop whenever it genuinely changes underneath us (a revert,
    // or the persistent value arriving from the backend).
    if (value !== lastProp) {
      lastProp = value;
      display = value;
    }
  });

  let holdTimer: ReturnType<typeof setTimeout> | null = null;
  let repeatTimer: ReturnType<typeof setInterval> | null = null;
  let morphTimer: ReturnType<typeof setTimeout> | null = null;

  function clamp(n: number): number {
    if (!Number.isFinite(n)) return display;
    return Math.min(max, Math.max(min, Math.round(n)));
  }

  /** Commit one step, clamped, and pop the value so the change is visible. */
  function bump(delta: number) {
    const next = clamp(display + delta * step);
    if (next === display) return; // already at the bound: no-op, no flash
    display = next;
    lastProp = next; // treat our own value as the latest known prop
    onchange(next);
    pop();
  }

  function pop() {
    morphing = false;
    if (morphTimer) clearTimeout(morphTimer);
    // One frame off, then on, so repeated steps retrigger the animation.
    requestAnimationFrame(() => {
      morphing = true;
      morphTimer = setTimeout(() => (morphing = false), 240);
    });
  }

  function stopHold() {
    if (holdTimer) {
      clearTimeout(holdTimer);
      holdTimer = null;
    }
    if (repeatTimer) {
      clearInterval(repeatTimer);
      repeatTimer = null;
    }
  }

  function startHold(delta: number) {
    stopHold();
    bump(delta);
    holdTimer = setTimeout(() => {
      repeatTimer = setInterval(() => bump(delta), REPEAT_MS);
    }, HOLD_DELAY_MS);
  }

  /** Clamp whatever was typed. Fires change only when the value really moves. */
  function commitTyped(e: Event) {
    const el = e.target as HTMLInputElement;
    const parsed = Number(el.value);
    const next = clamp(parsed);
    // Reflect the clamped value back so the field can never show garbage.
    el.value = String(next);
    if (next !== display) {
      display = next;
      lastProp = next;
      onchange(next);
      pop();
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === "ArrowUp") {
      e.preventDefault();
      bump(1);
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      bump(-1);
    } else if (e.key === "Home") {
      e.preventDefault();
      if (min !== display) {
        display = min;
        lastProp = min;
        onchange(min);
        pop();
      }
    } else if (e.key === "End") {
      e.preventDefault();
      if (max !== display) {
        display = max;
        lastProp = max;
        onchange(max);
        pop();
      }
    } else if (e.key === "Enter") {
      commitTyped(e);
    } else {
      return;
    }
    // Keep the caret where the user expects after a keyboard step.
    if (e.key !== "Enter") fieldEl?.select();
  }

  /**
   * Hold-to-repeat must also stop when the window loses the pointer, which
   * pointerup alone does not cover (drag off the button, alt-tab, etc.).
   */
  $effect(() => {
    const stop = () => stopHold();
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
    window.addEventListener("blur", stop);
    return () => {
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      window.removeEventListener("blur", stop);
      stopHold();
      if (morphTimer) clearTimeout(morphTimer);
    };
  });
</script>

<div class="stepper">
  <button
    class="step-btn"
    type="button"
    aria-label="Decrease {label}"
    disabled={display <= min}
    onpointerdown={(e) => { e.preventDefault(); startHold(-1); }}
    onpointerleave={stopHold}
    onkeydown={(e) => {
      // Native click already fires for Enter/Space; route those to a single
      // bump and let the browser's own activation be ignored below.
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        bump(-1);
      }
    }}
  >
    <svg viewBox="0 0 24 24" aria-hidden="true"><line x1="5" y1="12" x2="19" y2="12"/></svg>
  </button>

  <div class="value-wrap" class:pop={morphing}>
    <input
      bind:this={fieldEl}
      class="value"
      type="text"
      inputmode="numeric"
      value={display}
      aria-label={label}
      onchange={commitTyped}
      onkeydown={onKeydown}
    />
    {#if suffix}<span class="suffix" aria-hidden="true">{suffix}</span>{/if}
  </div>

  <button
    class="step-btn"
    type="button"
    aria-label="Increase {label}"
    disabled={display >= max}
    onpointerdown={(e) => { e.preventDefault(); startHold(1); }}
    onpointerleave={stopHold}
    onkeydown={(e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        bump(1);
      }
    }}
  >
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <line x1="5" y1="12" x2="19" y2="12" /><line x1="12" y1="5" x2="12" y2="19" />
    </svg>
  </button>
</div>

<style>
  .stepper {
    display: flex;
    align-items: center;
    gap: 2px;
    background-color: var(--bg-base);
    border: 1px solid var(--bg-overlay);
    border-radius: var(--radius-sm);
    padding: 1px;
    /* The stepper is a field: recessed, not raised. */
    transition: border-color 160ms ease, box-shadow 160ms ease;
  }

  /* Focus glow lives on the whole stepper so the buttons and field read as
     one control, without moving anything (box-shadow only). */
  .stepper:focus-within {
    border-color: var(--accent-dim);
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 16%, transparent);
  }

  /* 22x22 visual, 2px under HIG's 24x24 minimum. The ::after pad grows the
     target to 28x28; because it is absolutely positioned the stepper's own
     width (which is what the value field and the row lay out against) does not
     move by a single pixel. The drawn button stays 22x22. */
  .step-btn {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border-radius: 3px;
    color: var(--text-secondary);
    flex-shrink: 0;
    /* Sits inside a recessed field, so the buttons read raised at rest. */
    transition: background-color 140ms ease, color 140ms ease, transform 140ms var(--ease-spring), box-shadow 140ms ease;
  }

  .step-btn svg {
    width: 12px;
    height: 12px;
    stroke: currentColor;
    stroke-width: 2.4;
    stroke-linecap: round;
    fill: none;
  }

  .step-btn:hover:not(:disabled) {
    background-color: var(--bg-elevated);
    color: var(--text-primary);
  }

  .step-btn:active:not(:disabled) {
    transform: scale(0.88);
    /* Pressed: the button sinks into the field and the light inverts. */
  }

  /* -2px, not -3px: the buttons sit 2px apart from the value field, and a 3px
     pad would overlap the input's edge by 1px and steal clicks meant for it.
     22 + 4 = 26x26, still clear of the 24x24 minimum. */
  .step-btn::after {
    content: "";
    position: absolute;
    inset: -2px;
  }

  .step-btn:disabled { opacity: 0.35; cursor: default; }

  .step-btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  /* The typed value is its own tab stop and needs its own indicator; the
     wrapper's focus-within glow reads as "this control is active", not as
     "the caret is here". */
  .value:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 0;
    border-radius: 3px;
  }

  .value-wrap {
    display: flex;
    align-items: baseline;
    gap: 2px;
    padding: 0 2px;
    min-width: 46px;
    justify-content: center;
  }

  /* The typed value is its own control and was only 20px tall. An ::after pad
     CANNOT be used here: <input> is a replaced element and does not render
     pseudo-elements at all (verified - the pad measured 0px in the browser).
     So this uses the padding-plus-compensating-negative-margin technique: the
     box grows to 24px tall for hit testing, and -2px of margin top and bottom
     removes exactly that growth from layout, leaving the stepper's 22px row
     and every neighbour's position identical. Proven by measurement. */
  .value {
    width: 100%;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    text-align: center;
    color: var(--text-primary);
    font-size: 0.78rem;
    font-variant-numeric: tabular-nums;
    padding: 5px 0;
    margin: -2px 0;
  }

  .suffix {
    font-size: 0.68rem;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  /* Value pop: the number itself grows briefly on change. Transform only. */
  .value-wrap.pop {
    animation: valuePop 220ms var(--ease-spring);
  }

  @keyframes valuePop {
    0% { transform: scale(1); }
    45% { transform: scale(1.14); }
    100% { transform: scale(1); }
  }

  @media (prefers-reduced-motion: reduce) {
    .stepper, .step-btn { transition: none; }
    .step-btn:active:not(:disabled) { transform: none; }
    .value-wrap.pop { animation: none; }
  }
</style>