<script lang="ts">
  import { ACCOUNT, NAV } from "../lib/nav";
  import { parseEventId, parsePubkey, shortHex, shortNpub } from "../lib/nostr";
  import { router } from "../lib/router.svelte";
  import { prefs, session } from "../lib/session.svelte";
  import { SECTIONS } from "../lib/settings";
  import type { Filter } from "../lib/types";
  import Icon, { type IconName } from "./Icon.svelte";

  let { onclose }: { onclose: () => void } = $props();
  let q = $state("");
  let at = $state(0);
  type Entry = { label: string; icon: IconName; run: () => void; words?: string };
  const go = (to: string) => () => void router.go(to);
  const events = (f: Filter) => go(`/content?f=${encodeURIComponent(JSON.stringify(f))}`);

  const entries = $derived.by((): Entry[] => {
    const s = q.trim();
    const out: Entry[] = [];
    const pk = parsePubkey(s);
    const id = parseEventId(s);
    if (pk && session.can("users.view")) out.push({ label: `Open user ${shortNpub(pk)}`, icon: "users", run: go(`/users/${pk}`) });
    if (id && session.can("content.view")) out.push({ label: `Find event ${shortHex(id, 6)}`, icon: "content", run: events({ ids: [id] }) });
    if (pk && session.can("content.view")) out.push({ label: `Show events by ${shortNpub(pk)}`, icon: "content", run: events({ authors: [pk] }) });
    if (pk || id) return out;
    const all: Entry[] = [
      ...[...NAV.flat(), ACCOUNT].filter((i) => session.can(i.perm)).map((i) => ({ label: i.label, icon: i.icon, words: i.words, run: go(i.to) })),
      ...(session.can("settings.view") ? SECTIONS.map((x) => ({ label: `Settings: ${x.title}`, icon: "settings" as const, words: x.groups.flatMap((g) => g.fields.map((f) => f.label)).join(" "), run: go(`/settings/${x.key}`) })) : []),
      ...(["light", "dark", "system"] as const).map((t) => ({ label: t === "system" ? "Theme: same as this device" : `Theme: ${t}`, icon: "dashboard" as const, words: "appearance", run: () => void (prefs.theme = t) })),
      { label: "Sign out", icon: "out", words: "logout leave", run: () => void session.signOut() },
    ];
    const terms = s.toLowerCase().split(/\s+/).filter(Boolean);
    const score = (e: Entry) => {
      const l = e.label.toLowerCase();
      if (!terms.every((t) => l.includes(t) || e.words?.toLowerCase().includes(t))) return 0;
      return terms.length && l.startsWith(terms[0]) ? 3 : terms.every((t) => l.includes(t)) ? 2 : 1;
    };
    out.push(...(terms.length ? all.map((e) => [score(e), e] as const).filter(([n]) => n).sort((a, b) => b[0] - a[0]).map(([, e]) => e) : all.filter((e) => !e.label.startsWith("Settings:"))));
    if (s.length > 1 && session.can("users.view")) out.push({ label: `Search users for “${s}”`, icon: "search", run: go(`/users?search=${encodeURIComponent(s)}`) });
    if (s.length > 1 && session.can("content.view")) out.push({ label: `Search events for “${s}”`, icon: "search", run: events({ search: s }) });
    return out;
  });
  function pick(e?: Entry) {
    onclose();
    e?.run();
  }
  function keys(e: KeyboardEvent) {
    const n = entries.length;
    if (e.key === "ArrowDown") at = (at + 1) % n;
    else if (e.key === "ArrowUp") at = (at - 1 + n) % n;
    else if (e.key === "Enter") pick(entries[at]);
    else return;
    e.preventDefault();
    requestAnimationFrame(() => document.getElementById(`cmd-${at}`)?.scrollIntoView({ block: "nearest" }));
  }
  const open = (d: HTMLDialogElement) => {
    d.showModal();
    return () => d.close();
  };
</script>

<dialog {@attach open} aria-label="Find" oncancel={(e) => { e.preventDefault(); onclose(); }} onpointerdown={(e) => e.target === e.currentTarget && onclose()}>
  <div class="q">
    <Icon name="search" size={20} />
    <!-- svelte-ignore a11y_autofocus -->
    <input
      autofocus placeholder="Page, npub, note or event id" aria-label="Find a page, user or event" role="combobox" aria-expanded="true" aria-controls="cmds" aria-activedescendant="cmd-{at}"
      autocomplete="off" autocapitalize="off" spellcheck="false" bind:value={q} oninput={() => (at = 0)} onkeydown={keys}
    />
  </div>
  <div id="cmds" role="listbox" aria-label="Results">
    {#each entries as e, i (e.label)}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <div id="cmd-{i}" role="option" tabindex="-1" aria-selected={i === at} onclick={() => pick(e)} onpointermove={() => (at = i)}><Icon name={e.icon} />{e.label}</div>
    {:else}
      <p class="dim">Nothing matches.</p>
    {/each}
  </div>
</dialog>

<style>
  dialog { width: min(560px, calc(100vw - 24px)); margin: 12vh auto auto; padding: 0; border: 1px solid var(--line); border-radius: 12px; background: var(--sheet); color: var(--ink); box-shadow: 0 18px 50px rgb(8 24 34 / .28); overflow: hidden; }
  dialog::backdrop { background: rgb(9 26 36 / .5); }
  .q { display: flex; align-items: center; gap: 10px; padding: 0 16px; border-bottom: 1px solid var(--line); color: var(--dim); }
  input { flex: 1; min-width: 0; padding: 14px 0; border: 0; background: none; outline: none; font-size: 16px; color: var(--ink); }
  input::placeholder { color: var(--dim); }
  #cmds { max-height: min(400px, 55dvh); overflow: auto; padding: 6px; }
  [role="option"] { display: flex; align-items: center; gap: 10px; padding: 8px 10px; border-radius: 6px; cursor: pointer; overflow-wrap: anywhere; }
  [role="option"] :global(svg) { color: var(--dim); }
  [aria-selected="true"] { background: var(--well); }
  [aria-selected="true"] :global(svg) { color: var(--beam); }
  p { padding: 12px; }
  @media (max-width: 760px) { dialog { margin-top: 12px; } [role="option"] { padding: 11px 10px; } }
</style>
