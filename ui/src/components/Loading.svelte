<script lang="ts">
  let { rows = 6, height = 44 }: { rows?: number; height?: number } = $props();
</script>

<div role="status" aria-label="Loading">
  {#each { length: rows } as _}<div style:height="{height}px"><i></i></div>{/each}
</div>

<style>
  div > div { display: grid; align-items: center; border-top: 1px solid var(--line); }
  i { height: 10px; width: 55%; border-radius: 5px; background: var(--well); animation: wait 1.4s ease-in-out infinite alternate; }
  div:nth-child(2n) > i { width: 38%; }
  @keyframes wait { from { opacity: .5; } }
</style>
