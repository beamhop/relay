<script lang="ts">
  import { kindName } from "../lib/nostr";
  import type { WordFilter } from "../lib/types";
  import Chips from "./Chips.svelte";
  import Icon from "./Icon.svelte";

  let { value = $bindable(), disabled = false }: { value: WordFilter[]; disabled?: boolean } = $props();
  const uid = $props.id();
  const set = (i: number, p: Partial<WordFilter>) => (value = value.map((f, j) => (j === i ? { ...f, ...p } : f)));
  const add = () => (value = [...value, { id: Math.random().toString(36).slice(2, 10), pattern: "", isRegex: false, kinds: [], action: "reject", enabled: true }]);

  let sample = $state("");
  /** by position: matches, doesn't, null when a browser can't try it, undefined while it is being tried */
  let hits = $state.raw<(boolean | null | undefined)[]>([]);
  $effect(() => {
    const text = sample;
    const filters = value;
    if (!text) return void (hits = []);
    const plain = filters.map((f) => (f.isRegex && f.pattern ? undefined : !!f.pattern && text.toLowerCase().includes(f.pattern.toLowerCase())));
    const regex = filters.flatMap((f, i) => (f.isRegex && f.pattern ? [i] : []));
    hits = plain;
    if (!regex.length) return;
    let worker: Worker | undefined;
    let stop: ReturnType<typeof setTimeout>;
    const start = setTimeout(() => {
      worker = new Worker(new URL("../lib/regex-worker.ts", import.meta.url), { type: "module" });
      worker.onmessage = (e: MessageEvent<(boolean | null)[]>) => {
        clearTimeout(stop);
        hits = plain.map((h, i) => (regex.includes(i) ? e.data[regex.indexOf(i)] : h));
        worker?.terminate();
      };
      worker.postMessage({ patterns: regex.map((i) => filters[i].pattern), text });
      stop = setTimeout(() => {
        worker?.terminate();
        hits = plain.map((h) => h ?? null);
      }, 1500);
    }, 200);
    return () => {
      clearTimeout(start);
      clearTimeout(stop);
      worker?.terminate();
    };
  });
  const outcome = $derived.by(() => {
    if (!sample || hits.includes(undefined)) return "";
    const on = value.filter((f, i) => f.enabled && hits[i]);
    // the relay goes through them in order; "report" lets later filters still refuse
    const first = on.find((f) => f.action !== "report") ?? on[0];
    return !first ? "The relay would accept this text." : { reject: "The relay would refuse this text.", shadow: "The relay would drop this text without telling the sender.", report: "The relay would accept this text and file a report." }[first.action];
  });
</script>

<section class="stack">
  <h3>Word filters</h3>
  <p class="hint">Looked for in the content of every event, in upper or lower case.</p>
  {#if value.length}
    <div class="try field"><label for="{uid}-t">Try some text</label><textarea id="{uid}-t" class="area" rows="2" placeholder="Paste or type a message to see what the filters do with it" bind:value={sample}></textarea>{#if outcome}<p class="hint" role="status">{outcome}</p>{/if}</div>
  {/if}
  <ul class="list">
    {#each value as f, i (f.id || i)}
      <li class={["item stack", { off: !f.enabled }]}>
        <div class="row">
          <input class="switch" type="checkbox" role="switch" aria-label="Use this filter" {disabled} checked={f.enabled} onchange={(e) => set(i, { enabled: e.currentTarget.checked })} />
          <input class={["input grow", { mono: f.isRegex }]} aria-label="Text to look for" placeholder={f.isRegex ? "buy (now|today)" : "Word or phrase"} required={f.enabled} maxlength="1000" autocapitalize="off" spellcheck="false" {disabled} value={f.pattern} oninput={(e) => set(i, { pattern: e.currentTarget.value })} />
          {#if !disabled}<button type="button" class="btn plain icon sm" aria-label="Remove this filter" onclick={() => (value = value.filter((_, j) => j !== i))}><Icon name="trash" /></button>{/if}
        </div>
        <div class="row wrap opts">
          <select class="select auto" aria-label="What to do" {disabled} value={f.action} onchange={(e) => set(i, { action: e.currentTarget.value as WordFilter["action"] })}><option value="reject">Refuse the event</option><option value="shadow">Drop it silently</option><option value="report">Accept and report it</option></select>
          <div class="kinds"><Chips numeric label="Only in these kinds" placeholder="In all kinds" show={kindName} {disabled} bind:value={() => f.kinds, (kinds) => set(i, { kinds })} /></div>
          <label class="check"><input type="checkbox" {disabled} checked={f.isRegex} onchange={(e) => set(i, { isRegex: e.currentTarget.checked })} />Regular expression</label>
          {#if sample && f.pattern && hits[i] !== undefined}<span class="tag {hits[i] ? 'warn' : ''}">{hits[i] ? "Matches" : hits[i] === null ? "Can’t be tried in a browser" : "No match"}</span>{/if}
        </div>
      </li>
    {/each}
  </ul>
  {#if !disabled}<div><button type="button" class="btn" onclick={add}><Icon name="plus" />Add word filter</button></div>{/if}
</section>

<style>
  .off .opts, .off .input { opacity: .6; }
  .opts { padding-inline-start: 48px; }
  .kinds { width: 220px; }
  .try { padding: 14px; border-radius: 9px; background: var(--well); }
  @media (max-width: 760px) { .opts { padding: 0; } .kinds { width: 100%; } }
</style>
