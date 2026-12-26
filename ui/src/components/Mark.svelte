<script lang="ts">
  let { size = 28 }: { size?: number } = $props();
</script>

<svg width={size} height={size * 0.55} viewBox="0 0 60 33" fill="none" aria-hidden="true">
  <path d="M4 27a14 14 0 0 1 28 0a10 10 0 0 1 20 0" stroke="currentColor" stroke-width="4.6" stroke-linecap="round" /><circle cx="53" cy="27" r="5.6" fill="var(--beam)" />
</svg>
