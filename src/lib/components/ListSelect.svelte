<script lang="ts">
  /**
   * ListSelect - custom listbox replacing the native <select>.
   *
   * Keyboard (the whole point of the rewrite): ArrowDown/ArrowUp move the
   * active option, Home/End jump to the ends, Enter/Space pick, Escape closes
   * and returns focus to the trigger, Tab closes. Focus moves into the listbox
   * so screen readers announce real options (role="option" + aria-selected),
   * which a styled native select could never be made to do consistently.
   */
  interface Option {
    value: string;
    label: string;
  }

  interface Props {
    options: Option[];
    value: string;
    onchange: (value: string) => void;
    label: string;
    disabled?: boolean;
  }

  let { options, value, onchange, label, disabled = false }: Props = $props();

  let open = $state(false);
  let triggerEl = $state<HTMLButtonElement | null>(null);
  let panelEl = $state<HTMLElement | null>(null);
  let activeIndex = $state(0);

  let selectedIndex = $derived(Math.max(0, options.findIndex((o) => o.value === value)));
  let selectedLabel = $derived(options[selectedIndex]?.label ?? options[0]?.label ?? "");

  function openList() {
    if (disabled) return;
    activeIndex = selectedIndex;
    open = true;
  }

  function closeList(refocus = true) {
    open = false;
    if (refocus) triggerEl?.focus();
  }

  function choose(index: number) {
    const opt = options[index];
    if (!opt) return;
    if (opt.value !== value) onchange(opt.value);
    closeList();
  }

  /** Move the active highlight and keep the focused option in view. */
  function setActive(index: number) {
    const last = options.length - 1;
    activeIndex = Math.min(last, Math.max(0, index));
    requestAnimationFrame(() => {
      const items = panelEl?.querySelectorAll<HTMLElement>(".option");
      items?.[activeIndex]?.focus();
    });
  }

  function onPanelKeydown(e: KeyboardEvent) {
    switch (e.key) {
      case "ArrowDown":
        e.preventDefault();
        setActive(activeIndex + 1);
        break;
      case "ArrowUp":
        e.preventDefault();
        setActive(activeIndex - 1);
        break;
      case "Home":
        e.preventDefault();
        setActive(0);
        break;
      case "End":
        e.preventDefault();
        setActive(options.length - 1);
        break;
      case "Enter":
      case " ":
        e.preventDefault();
        choose(activeIndex);
        break;
      case "Escape":
        e.preventDefault();
        closeList();
        break;
      case "Tab":
        // Let focus move on, but never leave a floating panel behind.
        closeList(false);
        break;
      default:
        break;
    }
  }

  /** Close when clicking anywhere outside the control. */
  $effect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (triggerEl?.contains(target) || panelEl?.contains(target)) return;
      closeList(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  });

  // When the panel opens, put focus on the selected option so arrow keys work
  // immediately and the current choice is announced.
  $effect(() => {
    if (!open) return;
    requestAnimationFrame(() => {
      const items = panelEl?.querySelectorAll<HTMLElement>(".option");
      items?.[activeIndex]?.focus();
    });
  });
</script>

<div class="list-select">
  <button
    bind:this={triggerEl}
    class="trigger"
    class:open
    type="button"
    aria-haspopup="listbox"
    aria-expanded={open}
    aria-label={label}
    {disabled}
    onclick={() => (open ? closeList() : openList())}
    onkeydown={(e) => {
      if (!open && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
        e.preventDefault();
        openList();
      }
    }}
  >
    <span class="trigger-label">{selectedLabel}</span>
    <svg class="chevron" viewBox="0 0 24 24" aria-hidden="true">
      <polyline points="6 9 12 15 18 9" />
    </svg>
  </button>

  {#if open}
    <div
      class="panel"
      role="listbox"
      aria-label={label}
      tabindex="-1"
      bind:this={panelEl}
      onkeydown={onPanelKeydown}
    >
      {#each options as opt, i (opt.value)}
        <button
          class="option"
          class:active={i === activeIndex}
          class:selected={i === selectedIndex}
          type="button"
          role="option"
          aria-selected={i === selectedIndex}
          tabindex={i === activeIndex ? 0 : -1}
          onclick={() => choose(i)}
          onmousemove={() => (activeIndex = i)}
        >
          <span class="option-label">{opt.label}</span>
          {#if i === selectedIndex}
            <svg class="check" viewBox="0 0 24 24" aria-hidden="true">
              <polyline points="20 6 9 17 4 12" />
            </svg>
          {/if}
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .list-select { position: relative; min-width: 0; }

  .trigger {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    min-width: 150px;
    background-color: var(--bg-base);
    border: 1px solid var(--bg-overlay);
    border-radius: var(--radius-sm);
    color: var(--text-primary);
    font-size: 0.8rem;
    padding: 7px 10px;
    text-align: left;
    /* A field: recessed. Same rule as .text-input and the stepper. */
    transition:
      border-color 160ms ease,
      box-shadow 160ms ease,
      background-color 160ms ease;
  }

  .trigger:hover:not(:disabled) { border-color: var(--accent-dim); }

  .trigger:focus-visible {
    border-color: var(--accent-dim);
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .trigger:disabled { opacity: 0.5; cursor: default; }

  .trigger-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .chevron {
    width: 12px;
    height: 12px;
    flex-shrink: 0;
    stroke: currentColor;
    stroke-width: 2.2;
    fill: none;
    stroke-linecap: round;
    stroke-linejoin: round;
    transition: transform 200ms var(--ease-spring);
    color: var(--text-muted);
  }

  .trigger.open .chevron { transform: rotate(180deg); }

  .panel {
    position: absolute;
    z-index: 20;
    top: calc(100% + 4px);
    left: 0;
    right: 0;
    min-width: 100%;
    max-height: 220px;
    overflow-y: auto;
    background-color: var(--bg-elevated);
    border: 1px solid var(--bg-overlay);
    border-radius: var(--radius);
    padding: 4px;
    display: flex;
    flex-direction: column;
    gap: 1px;
    /* Float layer: keeps its existing drop shadow (a popover must clear the
       page below it) and adds the raised depth pair on top. */
    box-shadow: 0 10px 28px rgb(0 0 0 / 45%);
    transform-origin: top center;
    animation: panelIn 160ms var(--ease-out-expo);
  }

  @keyframes panelIn {
    from { opacity: 0; transform: translateY(-4px) scaleY(0.96); }
    to { opacity: 1; transform: translateY(0) scaleY(1); }
  }

  .option {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border-radius: var(--radius-sm);
    font-size: 0.78rem;
    color: var(--text-secondary);
    text-align: left;
    transition: background-color 120ms ease, color 120ms ease;
  }

  .option.active {
    background-color: var(--bg-overlay);
    color: var(--text-primary);
  }

  .option.selected { color: var(--accent-light); }

  /* Negative offset ON PURPOSE. The options live in .panel, which is
     overflow-y:auto and therefore clips on both axes; a positive offset would
     be cut off on the first and last option. A -2px offset draws the same 2px
     accent ring just inside the option box, so it is never clipped and never
     changes the option's size. */
  .option:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }

  .option-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .check {
    width: 12px;
    height: 12px;
    flex-shrink: 0;
    stroke: currentColor;
    stroke-width: 2.4;
    fill: none;
    stroke-linecap: round;
    stroke-linejoin: round;
  }

  @media (prefers-reduced-motion: reduce) {
    .trigger, .chevron, .option { transition: none; }
    .panel { animation: none; }
  }
</style>