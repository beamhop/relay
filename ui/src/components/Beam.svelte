<script lang="ts">
  import type { Snapshot } from "../lib/types";
  /** Every snapshot is a hop: an arc as high as the events that arrived per second, and below the line what was refused. */
  let { history }: { history: Snapshot[] } = $props();
  const SLOTS = 90;
  const [UP, DOWN] = [92, 26];
  let width = $state(800);
  const count = $derived(Math.min(SLOTS, Math.max(18, Math.floor(width / 20))));
  const w = $derived(width / count);
  const seen = $derived(history.slice(-count));
  const top = $derived(Math.max(1, ...seen.map((s) => s.eventsInPerSec)));
  const arcs = $derived(
    seen.map((s, i) => {
      const x = width - (seen.length - i) * w;
      // both directions share one scale
      const arc = (v: number, room: number, up: boolean) => (v > top * 0.03 ? `M${x + 0.8} ${UP}A${w / 2 - 0.8} ${Math.min(room, (v / top) * (UP - 8))} 0 0 ${up ? 1 : 0} ${x + w - 0.8} ${UP}` : "");
      return { at: s.at, in: arc(s.eventsInPerSec, UP - 8, true), out: arc(s.rejectedPerSec, DOWN - 4, false) };
    }),
  );
</script>

<div class="beam" bind:clientWidth={width}>
  <svg {width} height={UP + DOWN} role="img" aria-label="Events per second right now, one arc for every two seconds, with refused events below the line">
    <line x1="0" x2={width} y1={UP} y2={UP} />
    {#each arcs as a, i (a.at + "" + i)}
      <path d={a.in} class={{ last: i === arcs.length - 1 }} />
      <path d={a.out} class="refused" />
    {/each}
  </svg>
</div>

<style>
  .beam { min-width: 0; overflow: hidden; }
  line { stroke: var(--coast); stroke-width: 1; }
  path { fill: color-mix(in srgb, var(--data) 13%, transparent); stroke: var(--data); stroke-width: 1.5; stroke-linecap: round; }
  .last { stroke: var(--beam); stroke-width: 2.5; fill: color-mix(in srgb, var(--beam) 18%, transparent); }
  .refused { stroke: var(--bad); fill: color-mix(in srgb, var(--bad) 13%, transparent); }
</style>
