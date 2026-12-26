<script lang="ts">
  /** Ranked horizontal bars with their value at the end. */
  let { rows, format, empty }: { rows: { key: string; label: string; note?: string; value: number; href?: string }[]; format: (n: number) => string; empty: string } = $props();
  const max = $derived(Math.max(1, ...rows.map((r) => r.value)));
</script>

{#if rows.length}
  <ul>
    {#each rows as r (r.key)}
      <li>
        <div class="row top"><span class="grow any">{#if r.href}<a href={r.href}>{r.label}</a>{:else}{r.label}{/if}{#if r.note}<span class="tag note-tag">{r.note}</span>{/if}</span><span class="num">{format(r.value)}</span></div>
        <div class="bar" style:width="{Math.max(0.6, (r.value / max) * 100)}%"></div>
      </li>
    {/each}
  </ul>
{:else}
  <p class="dim">{empty}</p>
{/if}

<style>
  ul { display: grid; gap: 9px; }
  .bar { height: 6px; margin-top: 3px; border-radius: 0 3px 3px 0; background: var(--data); }
  .note-tag { margin-inline-start: 8px; }
</style>
