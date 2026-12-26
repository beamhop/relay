<script lang="ts">
  import { kindName, parsePubkey, shortNpub, kindLabel } from "../lib/nostr";
  import type { RetentionRule } from "../lib/types";
  import Chips from "./Chips.svelte";
  import Icon from "./Icon.svelte";

  let { value = $bindable(), disabled = false }: { value: RetentionRule[]; disabled?: boolean } = $props();
  const uid = $props.id();
  const set = (i: number, p: Partial<RetentionRule>) => (value = value.map((r, j) => (j === i ? { ...r, ...p } : r)));
  const number = (s: string) => (s === "" ? null : Number(s));
  function says(r: RetentionRule): string {
    const what = r.kinds?.length ? `the ${r.kinds.length > 1 ? "kinds" : "kind"} ${new Intl.ListFormat("en").format(r.kinds.map(kindName))}` : "all events";
    const parts = [r.maxAgeDays ? `deletes ${what} older than ${r.maxAgeDays} ${r.maxAgeDays === 1 ? "day" : "days"}` : "", r.maxPerPubkey ? `keeps only the newest ${r.maxPerPubkey} per person${r.maxAgeDays ? "" : ` of ${what}`}` : ""].filter(Boolean);
    if (!parts.length) return "Does nothing until you set an age or a number.";
    const s = parts.join(" and ") + (r.exemptPubkeys.length ? `, except from ${r.exemptPubkeys.length === 1 ? "one person" : `${r.exemptPubkeys.length} people`}` : "");
    return `${s[0].toUpperCase()}${s.slice(1)}.`;
  }
</script>

<section class="stack">
  <h3>Rules</h3>
  <ul class="list">
    {#each value as r, i (r.id || i)}
      <li class="item stack">
        <div class="row">
          <input class="switch" type="checkbox" role="switch" aria-label="Use this rule" {disabled} checked={r.enabled} onchange={(e) => set(i, { enabled: e.currentTarget.checked })} />
          <p class={["grow any", { dim: !r.enabled }]}>{says(r)}</p>
          {#if !disabled}<button type="button" class="btn plain icon sm" aria-label="Remove this rule" onclick={() => (value = value.filter((_, j) => j !== i))}><Icon name="trash" /></button>{/if}
        </div>
        <div class="fields">
          <div class="field"><label for="{uid}k{i}">Kinds</label><Chips id="{uid}k{i}" numeric placeholder="All kinds" show={kindLabel} {disabled} bind:value={() => r.kinds ?? [], (k) => set(i, { kinds: k.length ? k : null })} /></div>
          <div class="field"><label for="{uid}a{i}">Older than (days)</label><input id="{uid}a{i}" class="input" type="number" min="0" step="any" placeholder="Any age" {disabled} value={r.maxAgeDays ?? ""} oninput={(e) => set(i, { maxAgeDays: number(e.currentTarget.value) })} /></div>
          <div class="field"><label for="{uid}m{i}">Keep per person</label><input id="{uid}m{i}" class="input" type="number" min="0" placeholder="Any number" {disabled} value={r.maxPerPubkey ?? ""} oninput={(e) => set(i, { maxPerPubkey: number(e.currentTarget.value) })} /></div>
          <div class="field"><label for="{uid}e{i}">Never delete from</label><Chips id="{uid}e{i}" placeholder="npub or hex" parse={parsePubkey} show={(p: string) => shortNpub(parsePubkey(p) ?? p)} {disabled} bind:value={() => r.exemptPubkeys, (p) => set(i, { exemptPubkeys: p })} /></div>
        </div>
      </li>
    {/each}
  </ul>
  {#if !disabled}<div><button type="button" class="btn" onclick={() => (value = [...value, { id: Math.random().toString(36).slice(2, 10), enabled: true, kinds: null, maxAgeDays: null, maxPerPubkey: null, exemptPubkeys: [] }])}><Icon name="plus" />Add rule</button></div>{/if}
</section>

<style>
  .item { padding: 14px 0 18px; }
  @media (min-width: 761px) { .fields { grid-template-columns: 1fr 1fr; } }
</style>
