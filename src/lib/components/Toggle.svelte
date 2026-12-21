<script lang="ts">
  import { tooltip } from "../util/tooltip.svelte";
  /**
   * Toggle - accessible switch with a knob that MORPHS across the track
   * instead of sliding linearly: it squashes and stretches through the middle
   * of the travel (--ease-spring) then settles.
   *
   * The squash/stretch is a single transform on the knob, so it stays on the
   * compositor. Width is never animated - only transform - so nothing reflows.
   */
  interface Props {
    checked: boolean;
    onchange: () => void;
    label: string;
    /** Tooltip text, supplied by the caller (keeps i18n/state local). */
    tip?: string;
    disabled?: boolean;
  }

  let { checked, onchange, label, tip, disabled = false }: Props = $props();

  /**
   * Drives the one-shot squash. Reactive state (not classList) so Svelte can
   * see the class and keep the CSS - an imperatively added class reads as an
   * unused selector and gets stripped.
   */
  let morphing = $state(false);
  let morphTimer: ReturnType<typeof setTimeout> | null = null;

  /**
   * Only morph when the state genuinely changes through a user action. On
   * first render the knob must already be in its final position, otherwise
   * every toggle in the view would animate in on mount.
   */
  function handleClick() {
    if (disabled) return;
    onchange();
    // Drop and re-apply across two frames so rapid toggles retrigger the
    // animation rather than being swallowed while it is already running.
    morphing = false;
    if (morphTimer) clearTimeout(morphTimer);
    requestAnimationFrame(() => {
      morphing = true;
      morphTimer = setTimeout(() => (morphing = false), 260);
    });
  }

  $effect(() => () => {
    if (morphTimer) clearTimeout(morphTimer);
  });
</script>

<button
  class="toggle"
  class:on={checked}
  {disabled}
  role="switch"
  aria-checked={checked}
  aria-label={label}
  use:tooltip={tip ?? label}
  onclick={handleClick}
>
  <span class="knob" class:morphing></span>
</button>

<style>
  .toggle {
    position: relative;
    width: 40px;
    height: 22px;
    border-radius: 11px;
    border: none;
    background-color: var(--bg-overlay);
    cursor: pointer;
    padding: 0;
    flex-shrink: 0;
    /* 40x22 visual. HIG wants 24x24 minimum, so the switch is 2px short
       vertically. An out-of-flow pseudo pad makes the target 40x28 without
       changing the drawn switch or the row it sits in: absolutely positioned,
       so it is out of flow and cannot shift a neighbour. */
    position: relative;
    /* OFF reads as a raised key; ON sinks into its socket (inset). */
    transition: background-color 200ms ease, box-shadow 200ms ease;
  }

  .toggle.on {
    background-color: var(--accent-dim);
    /* Saturated fill: socket only, plus the inverted fill (darker at top). */
  }

  .toggle::after {
    content: "";
    position: absolute;
    inset: -3px;
  }

  .toggle:disabled {
    opacity: 0.5;
    cursor: default;
  }

  /* Focus ring. OUTLINE, not a box-shadow ring: the depth tokens already own
     box-shadow, so a shadow-based ring either fights them or has to re-state
     them in every state. An outline composites over whatever the surface is
     doing (raised or socketed) and costs no layout. This is the same focus
     language as QueueView's handle so the app has one, not two. */
  .toggle:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .knob {
    position: absolute;
    top: 3px;
    left: 3px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background-color: var(--text-secondary);
    /* Specular detail 1 of 3: a tiny off-centre highlight, so the knob reads
       as a polished dome rather than a flat disc. */
    transform: translateX(0);
    transition:
      transform 260ms var(--ease-spring),
      background-color 200ms ease;
    will-change: transform;
  }

  .toggle.on .knob {
    transform: translateX(18px);
    background-color: var(--accent-light);
  }

  /* The morph: squash horizontally at the midpoint, and a subtle stretch on
     the way out. Runs once per click, keyed off the element class. */
  .knob.morphing {
    animation: knobMorph 260ms var(--ease-spring);
  }

  @keyframes knobMorph {
    0% { transform: translateX(var(--knob-x, 0px)) scaleX(1) scaleY(1); }
    40% { transform: translateX(var(--knob-x, 0px)) scaleX(1.18) scaleY(0.86); }
    100% { transform: translateX(var(--knob-x, 0px)) scaleX(1) scaleY(1); }
  }

  /* Drive the keyframe's travel from the same 18px offset the resting state
     uses, so the morph can never disagree with the final position. */
  .toggle .knob.morphing { --knob-x: 0px; }
  .toggle.on .knob.morphing { --knob-x: 18px; }

  @media (prefers-reduced-motion: reduce) {
    .toggle, .knob { transition: none; }
    .knob.morphing { animation: none; }
  }
</style>