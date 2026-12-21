<script lang="ts">
  import { onMount } from "svelte";
  import { nav, type Tab } from "../state/nav.svelte";
  import { checkForUpdates, openUrl } from "../ipc/bridge";

  /**
   * Optical correction for the icons.
   *
   * Every icon sits in an identical 18x18 box and every path is centred in its
   * 24x24 viewBox, so the BOXES line up. What differs is how much of that box
   * each path actually fills: measured ink widths run 13.50 to 16.50, a 22
   * percent spread, so the optical left edge and the gap to the label wander
   * row to row. `scale` shrinks the fattest inks to the 13.50 house width
   * (uniform, so stroke weight stays proportional) and `dy` nudges an ink that
   * sits high. Both are applied to the svg, never to the row, so the 40px row
   * height, the 10px gap, the 12px padding and the 18px box are untouched and
   * every label starts at the same x.
   */
  const tabs: { id: Tab; label: string; icon: string }[] = [
    { id: "search", label: "Search", icon: "M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z" },
    { id: "explore", label: "Explore", icon: "M12 2L2 7l10 5 10-5-10-5zM2 17l10 5 10-5M2 12l10 5 10-5" },
    { id: "queue", label: "Queue", icon: "M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" },
    { id: "playlists", label: "Playlists", icon: "M9 18V5l12-2v13M6 18a3 3 0 100-6 3 3 0 000 6zM18 16a3 3 0 100-6 3 3 0 000 6z" },
    { id: "downloads", label: "Downloads", icon: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3" },
  ];

  /**
   * Vertical nudge for the one icon whose ink sits high in its box.
   *
   * I tried optical SCALING here to equalise ink widths (they run 13.5 to 16.5)
   * and it was the wrong tool: the outer <svg> ignores transform-origin, so the
   * scale resolved about (0,0) and both pulled the glyph left of centre and
   * knocked it off vertical centre (measured: Explore +1.2px, Settings +2.16px,
   * ink centre 9.00 -> 7.38). Scaling is gone.
   *
   * Measured facts without it: every icon's ink centre already sits on 9.00px
   * horizontally, and five of six are exactly on the text centre vertically.
   * Only Playlists is high, by 1.12px. So the fix is a pure CSS translation on
   * that one icon - no origin involved, no scaling, nothing else touched.
   */
  const ICON_DY: Partial<Record<string, number>> = { playlists: 1.12 };

  function iconStyle(id: string): string | undefined {
    const dy = ICON_DY[id];
    return dy ? `transform: translateY(${dy}px)` : undefined;
  }

  let update = $state<{ version: string; url: string } | null>(null);

  onMount(() => {
    const timer = setTimeout(async () => {
      const info = await checkForUpdates();
      if (info.available && info.version && info.url) {
        update = { version: info.version, url: info.url };
      }
    }, 5000);
    return () => clearTimeout(timer);
  });

  function setTab(tab: Tab) {
    nav.activeTab = tab;
    if (tab !== "playlist-detail") {
      nav.activePlaylistId = null;
    }
  }

  function isActive(tab: Tab): boolean {
    if (tab === "playlists") return nav.activeTab === "playlists" || nav.activeTab === "playlist-detail";
    return nav.activeTab === tab;
  }

  let activeIndex = $derived(tabs.findIndex(t => isActive(t.id)));
</script>

<nav class="sidebar">
  <div class="brand">
    <span class="brand-icon">&#9830;</span>
    <span class="brand-name">Sunder</span>
  </div>

  <div class="nav-items">
    {#if activeIndex >= 0}
      <div class="nav-pill" style="transform: translateY({activeIndex * 42}px)"></div>
    {/if}
    {#each tabs as tab (tab.id)}
      <button
        class="nav-btn"
        class:active={isActive(tab.id)}
        onclick={() => setTab(tab.id)}
      >
        <svg
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
          style={iconStyle(tab.id)}
        >
          <path d={tab.icon} />
        </svg>
        <span>{tab.label}</span>
      </button>
    {/each}
  </div>

  <div class="sb-spacer" aria-hidden="true"></div>

  <div class="nav-zone">
    <button
      class="nav-btn"
      class:active={nav.activeTab === "settings"}
      onclick={() => setTab("settings")}
    >
      <svg
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"

      >
        <circle cx="12" cy="12" r="3" />
        <path d="M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 11-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 11-4 0v-.09A1.65 1.65 0 009 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 11-2.83-2.83l.06-.06a1.65 1.65 0 00.33-1.82 1.65 1.65 0 00-1.51-1H3a2 2 0 110-4h.09A1.65 1.65 0 004.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 112.83-2.83l.06.06a1.65 1.65 0 001.82.33H9a1.65 1.65 0 001-1.51V3a2 2 0 114 0v.09a1.65 1.65 0 001 1.51 1.65 1.65 0 001.82-.33l.06-.06a2 2 0 112.83 2.83l-.06.06a1.65 1.65 0 00-.33 1.82V9a1.65 1.65 0 001.51 1H21a2 2 0 110 4h-.09a1.65 1.65 0 00-1.51 1z" />
      </svg>
      <span>Settings</span>
    </button>
  </div>

  {#if update}
    <button class="update-hint" onclick={() => update && openUrl(update.url)}>
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
        <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
        <polyline points="7 10 12 15 17 10" />
        <line x1="12" y1="15" x2="12" y2="3" />
      </svg>
      <span>{update.version} available</span>
    </button>
  {/if}
</nav>

<style>
  .sidebar {
    width: 200px;
    min-width: 200px;
    max-width: 200px;
    height: 100vh;
    background: var(--bg-surface);
    border-right: 1px solid var(--bg-overlay);
    display: flex;
    flex-direction: column;
    flex-shrink: 0;
    /* Bottom padding tracks the measured player height so the Settings zone
       sits flush above the bar when it is showing, and no dead gap is reserved
       when it is hidden. */
    padding: 16px 0 var(--player-height);
    overflow-y: auto;
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 20px 20px;
  }

  .brand-icon {
    font-size: 1.4rem;
    color: var(--accent);
    display: inline-block;
  }

  .brand-name {
    font-size: 1.1rem;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-primary);
  }

  .nav-items {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0 8px;
    position: relative;
  }

  .sb-spacer {
    flex: 1 1 auto;
    min-height: 12px;
  }

  .nav-zone {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 10px 8px;
    border-top: 1px solid var(--bg-overlay);
  }

  .nav-pill {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 40px;
    background: var(--bg-elevated);
    border-radius: var(--radius);
    border-left: 3px solid var(--accent);
    transition: transform 400ms var(--ease-out-expo);
    pointer-events: none;
  }

  .nav-btn {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 12px;
    height: 40px;
    border-radius: var(--radius);
    font-size: 0.9rem;
    font-weight: 500;
    color: var(--text-secondary);
    transition: color 200ms ease, transform 150ms ease;
    position: relative;
    z-index: 1;
  }

  /* Active-nav underline: a small accent bar that slides in from the left
     edge and stays while the tab is active. transform-only, 200ms. */
  .nav-btn::before {
    content: "";
    position: absolute;
    left: 0;
    top: 50%;
    width: 3px;
    height: 18px;
    border-radius: 2px;
    background: var(--accent);
    transform: translateY(-50%) scaleY(0);
    transform-origin: center;
    transition: transform 200ms var(--ease-out-expo);
  }

  .nav-btn:hover {
    color: var(--text-primary);
  }

  .nav-btn:hover::before {
    transform: translateY(-50%) scaleY(0.35);
  }

  .nav-btn:active {
    transform: scale(0.97);
  }

  .nav-btn.active {
    color: var(--accent);
  }

  .nav-btn.active::before {
    transform: translateY(-50%) scaleY(1);
  }

  .nav-btn svg {
    width: 18px;
    height: 18px;
    flex-shrink: 0;
  }

  .update-hint {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0 12px 12px;
    padding: 8px 12px;
    font-size: 0.75rem;
    font-weight: 600;
    color: var(--accent);
    background: var(--bg-elevated);
    border-radius: var(--radius);
    cursor: pointer;
    transition: background 200ms ease, color 200ms ease;
  }

  .update-hint:hover {
    background: var(--accent);
    color: #121212;
  }

  .update-hint:active {
    opacity: 0.8;
  }

  .update-hint svg {
    width: 14px;
    height: 14px;
    flex-shrink: 0;
  }


</style>
