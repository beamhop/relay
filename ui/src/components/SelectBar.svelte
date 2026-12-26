<script lang="ts">
  import type { Snippet } from "svelte";
  let { count, clear, busy = false, children }: { count: number; clear: () => void; busy?: boolean; children: Snippet } = $props();
</script>

{#if count}
  <div class="bar" role="toolbar" aria-label="Actions for the selection">
    <span class="strong nowrap">{count} selected</span>
    <fieldset disabled={busy} class="row wrap">{@render children()}</fieldset>
    <button type="button" class="btn sm plain end" onclick={clear}>Clear</button>
  </div>
{/if}

<style>
  .bar { position: sticky; bottom: 16px; z-index: 5; display: flex; align-items: center; gap: 8px 14px; flex-wrap: wrap; padding: 9px 9px 9px 16px; border-radius: 10px; background: var(--sheet); border: 1px solid var(--edge); box-shadow: 0 8px 28px rgb(8 24 34 / .18); }
  fieldset { gap: 6px; }
  @media (max-width: 760px) { .bar { bottom: calc(68px + env(safe-area-inset-bottom)); } }
</style>
