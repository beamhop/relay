<script lang="ts">
  import { qr } from "../lib/qr";
  let { text, label }: { text: string; label: string } = $props();
  const code = $derived(qr(text));
  const d = $derived(code.map((row, y) => row.map((on, x) => (on ? `M${x} ${y}h1v1h-1z` : "")).join("")).join(""));
</script>

<svg viewBox="-3 -3 {code.length + 6} {code.length + 6}" role="img" aria-label={label} shape-rendering="crispEdges"><path fill="#fff" d="M-3-3h999v999H-3z" /><path fill="#000" {d} /></svg>

<style>
  svg { width: min(220px, 100%); border-radius: 8px; border: 1px solid var(--line); }
</style>
