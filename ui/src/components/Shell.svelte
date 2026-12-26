<script lang="ts">
  import type { Component } from "svelte";
  import { get } from "../lib/api";
  import { live } from "../lib/live.svelte";
  import { ACCOUNT, NAV, ROUTES, TABS } from "../lib/nav";
  import { nameOf } from "../lib/nostr";
  import { href, match, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Paged, Report } from "../lib/types";
  import { message, query, refresh } from "../lib/ui.svelte";
  import Avatar from "./Avatar.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import Mark from "./Mark.svelte";

  const mod = /Mac|iPhone|iPad/.test(navigator.userAgent) ? "⌘" : "Ctrl";
  let menu = $state(false);
  let palette = $state(false);
  let main: HTMLElement;

  const found = $derived.by(() => {
    for (const r of ROUTES) {
      const params = match(r.path, router.path);
      if (params) return { r, params };
    }
  });
  const allowed = $derived(!found || session.can(found.r.perm));
  // someone without the dashboard still gets a start page
  const nav = $derived(NAV.map((g) => g.filter((i) => session.can(i.perm))).filter((g) => g.length));
  const current = (to: string) => (to === "/" ? router.path === "/" : router.path === to || router.path.startsWith(`${to}/`));

  let page = $state.raw<{ C: Component<any>; path: string } | null>(null);
  let failed = $state.raw<unknown>(null);
  $effect(() => {
    const r = allowed ? found?.r : undefined;
    failed = null;
    if (!r) return void (page = null);
    let on = true;
    r.load().then(
      (m) => on && (page = { C: m.default, path: r.path }),
      (e) => on && (failed = e),
    );
    return () => (on = false);
  });
  $effect(() => {
    document.title = `${found?.r.title ?? "Not found"} – ${session.system?.name ?? "beamhop"}`;
  });
  $effect(() => {
    if (!session.can("dashboard.view")) return;
    live.start();
    return () => live.stop();
  });

  const open = query(["reports"], () => (session.can("reports.view") ? get<Paged<Report>>("/reports", { status: "open", limit: 1 }).then((r) => r.total) : undefined), () => 120_000);
  const name = $derived(session.system?.name ?? "beamhop");

  function keys(e: KeyboardEvent) {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "k") {
      e.preventDefault();
      palette = !palette;
    }
  }

  // pulling the page down reloads it: an installed app has no reload button
  let pull = $state(0);
  let from: { x: number; y: number } | null = null;
  function touch(e: TouchEvent) {
    from = scrollY <= 0 && e.touches.length === 1 && !(e.target as Element).closest("dialog, .map") ? { x: e.touches[0].clientX, y: e.touches[0].clientY } : null;
  }
  function drag(e: TouchEvent) {
    if (!from) return;
    const dy = e.touches[0].clientY - from.y;
    if (Math.abs(e.touches[0].clientX - from.x) > 30 || dy < -5) from = null;
    pull = from && dy > 12 ? Math.min(80, (dy - 12) / 2) : 0;
  }
  function release() {
    if (pull > 55) refresh("*");
    from = null;
    pull = 0;
  }
</script>

<svelte:window onkeydown={keys} />
<a class="skip" href="#main" onclick={(e) => { e.preventDefault(); main.focus(); }}>Skip to content</a>

{#snippet link(i: { to: string; label: string; icon: any })}
  <a href={href(i.to)} aria-current={current(i.to) ? "page" : undefined} onclick={() => (menu = false)}>
    <Icon name={i.icon} />{i.label}
    {#if i.to === "/reports" && open.data}<span class="count num"><span class="sr">, open: </span>{open.data > 999 ? "999+" : open.data}</span>{/if}
  </a>
{/snippet}

<div class="shell">
  <div class="rail">
    <a class="brand" href={href("/")}><Mark /><span class="clip">{name}</span></a>
    <button type="button" class="find" onclick={() => (palette = true)}><Icon name="search" size={16} />Find<kbd>{mod} K</kbd></button>
    <nav aria-label="Main">{#each nav as g}<div>{#each g as i (i.to)}{@render link(i)}{/each}</div>{/each}</nav>
    <div class="foot">
      <a class="me" href={href("/account")} aria-current={current("/account") ? "page" : undefined}>
        <Avatar pubkey={session.me!.pubkey} profile={session.me!.profile} size={28} />
        <span class="who"><span class="clip">{nameOf(session.me!.pubkey, session.me!.profile)}</span><span class="dim small">{session.me!.role}</span></span>
      </a>
    </div>
  </div>

  <header class="bar">
    <a class="brand" href={href("/")}><Mark size={26} /><span class="clip">{name}</span></a>
    <button type="button" class="btn plain icon" aria-label="Find" onclick={() => (palette = true)}><Icon name="search" size={20} /></button>
    <a class="btn plain icon" aria-label="Account" href={href("/account")}><Avatar pubkey={session.me!.pubkey} profile={session.me!.profile} size={26} /></a>
  </header>

  <main id="main" tabindex="-1" bind:this={main} ontouchstart={touch} ontouchmove={drag} ontouchend={release} ontouchcancel={release}>
    {#if pull}<div class="pull small dim" style:height="{pull}px">{pull > 55 ? "Release to refresh" : "Pull to refresh"}</div>{/if}
    <div class="inner">
      {#if !found}
        <div class="page"><h1>Page not found</h1><p>There is nothing at this address. <a href={href("/")}>Go to the dashboard</a></p></div>
      {:else if !allowed}
        <div class="page"><h1>{found.r.title}</h1><p>Your role ({session.me!.role}) doesn’t include this page. An owner can change your role.</p></div>
      {:else if failed}
        <div class="page"><h1>{found.r.title}</h1><p>This page didn’t load. The panel may have been updated: reload to get the new version.</p><div><button class="btn" onclick={() => location.reload()}>Reload</button></div><p class="small dim">{message(failed)}</p></div>
      {:else if page && page.path === found.r.path}
        {const C = $derived(page.C)}
        <svelte:boundary>
          {#key Object.values(found.params).length && found.r.path !== "/settings/:section" ? router.path : found.r.path}<C {...found.params} />{/key}
          {#snippet failed(e, reset)}
            <div class="page"><h1>{found.r.title}</h1><p>Something on this page broke.</p><pre class="note bad">{message(e)}</pre><div><button class="btn" onclick={reset}>Try again</button></div></div>
          {/snippet}
        </svelte:boundary>
      {/if}
    </div>
  </main>

  <nav class="tabs-bar" aria-label="Main">
    {#each nav.flat().filter((i) => TABS.includes(i.to)).sort((a, b) => TABS.indexOf(a.to) - TABS.indexOf(b.to)) as i (i.to)}{@render link(i)}{/each}
    <button type="button" onclick={() => (menu = true)}><Icon name="menu" />More</button>
  </nav>
</div>

{#if menu}
  <Dialog title={name} onclose={() => (menu = false)}>
    <nav class="sheet" aria-label="All pages">{#each [...nav, [ACCOUNT]] as g}<div>{#each g as i (i.to)}{@render link(i)}{/each}</div>{/each}</nav>
  </Dialog>
{/if}
{#if palette}
  {#await import("./Palette.svelte") then { default: Palette }}<Palette onclose={() => (palette = false)} />{/await}
{/if}

<style>
  .skip { position: fixed; top: -60px; left: 12px; z-index: 20; padding: 8px 14px; background: var(--ink); color: var(--sheet); border-radius: 0 0 8px 8px; }
  .skip:focus { top: 0; }
  .shell { display: grid; grid-template-columns: var(--rail) minmax(0, 1fr); min-height: 100dvh; }
  .rail { position: sticky; top: 0; height: 100dvh; display: flex; flex-direction: column; gap: 12px; padding: 18px 12px 12px; overflow-y: auto; }
  .brand { display: flex; align-items: center; gap: 10px; padding: 0 8px; color: var(--ink); font-weight: 700; font-size: 15px; text-decoration: none; min-width: 0; }
  .find { display: flex; align-items: center; gap: 9px; padding: 6px 8px; border: 1px solid var(--line); border-radius: 7px; background: var(--sheet); color: var(--dim); }
  .find:hover { border-color: var(--edge); }
  kbd { margin-inline-start: auto; font: 11.5px B612, sans-serif; }
  .rail nav { display: grid; gap: 14px; }
  .rail nav a, .sheet a { position: relative; display: flex; align-items: center; gap: 10px; padding: 6px 8px; border-radius: 6px; color: var(--ink); text-decoration: none; }
  .rail nav a :global(svg), .sheet a :global(svg) { color: var(--dim); }
  .rail nav a:hover, .me:hover { background: color-mix(in srgb, var(--sheet) 60%, transparent); }
  .rail a[aria-current], .sheet a[aria-current] { font-weight: 700; }
  .rail nav a[aria-current] { background: var(--sheet); }
  .rail a[aria-current] :global(svg), .sheet a[aria-current] :global(svg) { color: var(--beam); }
  .count { margin-inline-start: auto; min-width: 20px; padding: 0 6px; border-radius: 10px; background: var(--beam); color: light-dark(#fff, #2a0c1a); font-size: 12px; font-weight: 700; text-align: center; }
  .foot { margin-top: auto; }
  .me { display: flex; gap: 10px; align-items: center; padding: 7px 8px; border-radius: 7px; color: inherit; text-decoration: none; }
  .who { display: grid; min-width: 0; line-height: 1.3; }
  .bar, .tabs-bar { display: none; }
  main { background: var(--sheet); min-width: 0; outline: none; border-inline-start: 1px solid var(--line); }
  .inner { max-width: 1240px; padding: 28px 36px 60px; }
  .pull { display: grid; place-items: end center; overflow: hidden; }
  .sheet { display: grid; gap: 10px; }
  .sheet > div { display: grid; grid-template-columns: 1fr 1fr; gap: 2px 8px; }
  .sheet > div + div { border-top: 1px solid var(--line); padding-top: 10px; }
  .sheet a { padding: 11px 8px; }
  @media (max-width: 1080px) { .inner { padding: 24px 24px 56px; } }
  @media (max-width: 760px) {
    .shell { display: block; }
    .rail { display: none; }
    .bar { position: sticky; top: 0; z-index: 6; display: flex; align-items: center; gap: 2px; padding: calc(4px + env(safe-area-inset-top)) 8px 4px 10px; background: var(--water); }
    .bar .brand { flex: 1; }
    main { min-height: calc(100dvh - 50px); border: 0; }
    .inner { padding: 18px 16px calc(92px + env(safe-area-inset-bottom)); }
    .tabs-bar { position: fixed; z-index: 6; inset: auto 0 0; display: flex; padding: 0 4px env(safe-area-inset-bottom); background: var(--water); border-top: 1px solid var(--line); }
    .tabs-bar > :global(*) { flex: 1; position: relative; display: grid; justify-items: center; gap: 2px; padding: 8px 2px 7px; border: 0; background: none; color: var(--dim); font-size: 11.5px; text-decoration: none; }
    .tabs-bar a[aria-current] { color: var(--ink); font-weight: 700; }
    .tabs-bar a[aria-current] :global(svg) { color: var(--beam); }
    .tabs-bar .count { position: absolute; top: 3px; left: calc(50% + 6px); margin: 0; font-size: 11px; }
  }
</style>
