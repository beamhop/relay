<script lang="ts">
  import type { Snippet } from "svelte";
  let { title, text, children }: { title: string; text?: string; children?: Snippet } = $props();
</script>

<div class="empty stack tight">
  <p class="strong">{title}</p>
  {#if text}<p class="dim">{text}</p>{/if}
  {#if children}<div class="row wrap act">{@render children()}</div>{/if}
</div>

<style>
  .empty { padding: 32px 0; max-width: 60ch; }
  .act { margin-top: 10px; }
</style>
