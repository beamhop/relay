<script lang="ts">
  import { tick, untrack } from "svelte";
  import { cleanFilter, kindLabel, kindName, parseEventId, parsePubkey, shortHex, shortNpub } from "../lib/nostr";
  import type { Filter } from "../lib/types";
  import { message } from "../lib/ui.svelte";
  import Chips from "./Chips.svelte";
  import Icon from "./Icon.svelte";

  let { filters, apply }: { filters: Filter[]; apply: (f: Filter[]) => void } = $props();
  const uid = $props.id();
  const local = (t?: number) => (t ? new Date(t * 1000 - new Date(t * 1000).getTimezoneOffset() * 60_000).toISOString().slice(0, 16) : "");
  const unix = (s: string) => (s ? Math.floor(new Date(s).getTime() / 1000) : undefined);
  const read = (f: Filter) => ({
    search: f.search ?? "", kinds: f.kinds ?? [], authors: f.authors ?? [], ids: f.ids ?? [], since: local(f.since), until: local(f.until),
    tags: Object.entries(f).filter(([k]) => k[0] === "#").map(([k, v]) => ({ name: k.slice(1), values: v as string[] })),
  });
  const write = () => {
    const f: Filter = {};
    if (b.search.trim()) f.search = b.search.trim();
    if (b.kinds.length) f.kinds = b.kinds;
    if (b.authors.length) f.authors = b.authors;
    if (b.ids.length) f.ids = b.ids;
    for (const t of b.tags) if (/^[a-zA-Z]$/.test(t.name) && t.values.length) f[`#${t.name}`] = [...(f[`#${t.name}`] ?? []), ...t.values];
    if (unix(b.since)) f.since = unix(b.since);
    if (unix(b.until)) f.until = unix(b.until);
    return f;
  };
  const show = (fs: Filter[]) => JSON.stringify(fs.length === 1 ? fs[0] : fs, null, 2);
  let json = $state(false);
  let text = $state("");
  let error = $state("");
  let b = $state(read({}));
  $effect(() => {
    const fs = filters;
    untrack(() => {
      b = read(fs[0]);
      text = show(fs);
      // the form edits one filter; several stay as JSON
      if (fs.length > 1) json = true;
    });
  });
  function parse(): Filter[] {
    const v: unknown = JSON.parse(text.trim() || "{}");
    const l = Array.isArray(v) ? v : [v];
    if (!l.length || !l.every((x) => x && typeof x === "object" && !Array.isArray(x))) throw new Error("Write a filter object, or a list of them.");
    return l.map(cleanFilter);
  }
  function swap(to: boolean) {
    error = "";
    if (to) text = show([write()]);
    else {
      try {
        const l = parse();
        if (l.length > 1) return void (error = "The form can only edit one filter.");
        b = read(l[0]);
      } catch (e) {
        return void (error = message(e));
      }
    }
    json = to;
  }
  async function submit() {
    error = "";
    // what is still being typed in a list counts too
    (document.activeElement as HTMLElement | null)?.blur();
    await tick();
    try {
      apply(json ? parse() : [write()]);
    } catch (e) {
      error = message(e);
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<!-- a <form> can't be nested in a dialog's, so Enter is handled here -->
<div class="stack" role="search" aria-label="Filter events" onkeydown={(e) => e.key === "Enter" && !e.defaultPrevented && (e.target as Element).matches("input:not([type=checkbox])") && (e.preventDefault(), void submit())} tabindex="-1">
  {#if json}
    <div class="field"><label for="{uid}j">Filter as JSON</label><textarea id="{uid}j" class="area mono" rows="12" spellcheck="false" aria-invalid={!!error} bind:value={text}></textarea></div>
  {:else}
    <div class="field"><label for="{uid}s">Text</label><input id="{uid}s" class="input" type="search" placeholder="Words in the event" bind:value={b.search} /></div>
    <div class="field">
      <label for="{uid}k">Kinds</label><Chips id="{uid}k" numeric placeholder="1, 7, 30023" show={kindLabel} bind:value={b.kinds} />
      <div class="row wrap quick">{#each [0, 1, 6, 7, 1984, 30023].filter((k) => !b.kinds.includes(k)) as k}<button type="button" class="tag" onclick={() => (b.kinds = [...b.kinds, k])}>{kindName(k)}</button>{/each}</div>
    </div>
    <div class="field"><label for="{uid}a">Authors</label><Chips id="{uid}a" placeholder="npub or hex" parse={parsePubkey} show={shortNpub} bind:value={b.authors} /></div>
    <div class="fields two">
      <div class="field"><label for="{uid}f">From</label><input id="{uid}f" class="input" type="datetime-local" bind:value={b.since} /></div>
      <div class="field"><label for="{uid}u">Until</label><input id="{uid}u" class="input" type="datetime-local" bind:value={b.until} /></div>
    </div>
    <div class="field"><label for="{uid}i">Event ids</label><Chips id="{uid}i" placeholder="note1… or hex" parse={parseEventId} show={(v: string) => shortHex(v, 5)} bind:value={b.ids} /></div>
    {#each b.tags as t, i}
      <div class="field">
        <span class="label">Tag</span>
        <div class="row top"><input class="input letter" maxlength="1" aria-label="Tag letter" bind:value={t.name} /><div class="grow"><Chips label="Values of tag {t.name}" placeholder="Values" bind:value={t.values} /></div><button type="button" class="btn plain icon sm" aria-label="Remove this tag" onclick={() => b.tags.splice(i, 1)}><Icon name="close" /></button></div>
      </div>
    {/each}
    <div><button type="button" class="link small" onclick={() => b.tags.push({ name: "t", values: [] })}>Add a tag</button></div>
  {/if}
  {#if error}<p class="hint bad" role="alert">{error}</p>{/if}
  <!-- keeps focus where it is on press: a list's blur adds what was typed and would move the button away -->
  <div class="row wrap"><button type="button" class="btn main" onmousedown={(e) => e.preventDefault()} onclick={submit}>Apply</button><button type="button" class="btn plain" onclick={() => apply([{}])}>Reset</button><button type="button" class="link small end" onclick={() => swap(!json)}>{json ? "Use the form" : "Edit as JSON"}</button></div>
</div>

<style>
  div[role="search"] { outline: none; gap: 14px; }
  .quick { gap: 4px; }
  .letter { width: 44px; text-align: center; }
  .two { grid-template-columns: 1fr; }
</style>
