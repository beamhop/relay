<script lang="ts">
  import { router } from "../lib/router.svelte";
  import { leaveGuard } from "../lib/ui.svelte";
  /** Shown while a form has unsaved changes; also asks before the page is left. The save button submits the form around it. */
  let { dirty, busy, discard }: { dirty: boolean; busy: boolean; discard: () => void } = $props();
  $effect(() => {
    if (!dirty) return;
    router.guard = leaveGuard;
    return () => (router.guard = null);
  });
</script>

{#if dirty}
  <div class="bar"><span class="grow">Unsaved changes</span><button type="button" class="btn plain" disabled={busy} onclick={discard}>Discard</button><button class="btn main" disabled={busy}>Save changes</button></div>
{/if}

<style>
  .bar { position: sticky; bottom: 16px; z-index: 5; display: flex; align-items: center; gap: 8px; padding: 9px 9px 9px 16px; border-radius: 10px; background: var(--sheet); border: 1px solid var(--edge); box-shadow: 0 8px 28px rgb(8 24 34 / .18); }
  @media (max-width: 760px) { .bar { bottom: calc(68px + env(safe-area-inset-bottom)); } }
</style>
