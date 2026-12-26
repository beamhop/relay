<script lang="ts">
  import world from "../assets/world.json";
  import { plural } from "../lib/format";
  import { HEIGHT, project, WIDTH } from "../lib/geo";
  import type { GeoPoint } from "../lib/types";
  import Icon from "./Icon.svelte";

  let { points, metric }: { points: GeoPoint[]; metric: "connections" | "events" } = $props();
  let zoom = $state(1);
  let cx = $state(WIDTH / 2);
  let cy = $state(HEIGHT / 2);
  let width = $state(700);
  let near = $state<GeoPoint | null>(null);
  let drag: { x: number; y: number } | null = null;

  const vw = $derived(WIDTH / zoom);
  const vh = $derived(HEIGHT / zoom);
  const x0 = $derived(Math.max(0, Math.min(WIDTH - vw, cx - vw / 2)));
  const y0 = $derived(Math.max(0, Math.min(HEIGHT - vh, cy - vh / 2)));
  /** map units per screen pixel */
  const px = $derived(vw / Math.max(1, width));
  const max = $derived(Math.max(1, ...points.map((p) => p[metric])));
  // the area shows the amount
  const dots = $derived(
    points
      .filter((p) => p[metric] > 0)
      .map((p) => ({ p, at: project(p.lon, p.lat), r: 4 + 13 * Math.sqrt(p[metric] / max) }))
      .sort((a, b) => b.r - a.r),
  );
  const place = (p: GeoPoint) => (p.city ? `${p.city}, ${p.countryName}` : p.countryName);
  function scale(f: number) {
    // the first step in goes to the busiest place, later ones stay where you are
    const [mx, my] = zoom === 1 && dots.length ? dots[0].at : [x0 + vw / 2, y0 + vh / 2];
    zoom = Math.max(1, Math.min(12, zoom * f));
    [cx, cy] = [mx, my];
  }
  function move(e: PointerEvent) {
    const box = (e.currentTarget as Element).getBoundingClientRect();
    if (drag) {
      [cx, cy] = [x0 + vw / 2 - (e.clientX - drag.x) * px, y0 + vh / 2 - (e.clientY - drag.y) * px];
      drag = { x: e.clientX, y: e.clientY };
      return;
    }
    const [mx, my] = [x0 + (e.clientX - box.left) * px, y0 + (e.clientY - box.top) * px];
    let best: GeoPoint | null = null;
    let low = Infinity;
    for (const d of dots) {
      const dist = Math.hypot(d.at[0] - mx, d.at[1] - my) / px - d.r;
      if (dist < 12 && dist < low) [low, best] = [dist, d.p];
    }
    near = best;
  }
  const shown = $derived(near && dots.find((d) => d.p === near));
</script>

<div class="map" bind:clientWidth={width}>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <svg
    viewBox="{x0} {y0} {vw} {vh}" class={{ zoomed: zoom > 1 }}
    onpointerdown={(e) => {
      move(e);
      if (zoom > 1) { drag = { x: e.clientX, y: e.clientY }; e.currentTarget.setPointerCapture(e.pointerId); }
    }}
    onpointermove={move} onpointerup={() => (drag = null)} onpointercancel={() => (drag = null)} onpointerleave={() => !drag && (near = null)}
  >
    <path d={world.land} class="land" stroke-width={px * 0.8} />
    <path d={world.borders} class="border" stroke-width={px * 0.5} />
    {#each dots as d (d.p)}
      <circle cx={d.at[0]} cy={d.at[1]} r={d.r * px} stroke-width={px * 1.25} class={{ near: d.p === near }} />
      <circle cx={d.at[0]} cy={d.at[1]} r={1.8 * px} class="mid" />
    {/each}
  </svg>
  {#if shown}
    <div class="tip small" style:left="{Math.max(80, Math.min(width - 80, (shown.at[0] - x0) / px))}px" style:top="{(shown.at[1] - y0) / px + ((shown.at[1] - y0) / px < 80 ? shown.r + 6 : -shown.r - 48)}px">
      <span class="strong num">{plural(shown.p[metric], metric === "events" ? "event" : "connection")}</span><span class="dim">{place(shown.p)}</span>
    </div>
  {/if}
  <div class="zoom">
    <button type="button" class="btn sm icon" aria-label="Zoom in" disabled={zoom >= 12} onclick={() => scale(1.8)}><Icon name="plus" /></button>
    <button type="button" class="btn sm icon" aria-label="Zoom out" disabled={zoom <= 1} onclick={() => scale(1 / 1.8)}><Icon name="minus" /></button>
  </div>
</div>

<style>
  .map { position: relative; border-radius: 10px; overflow: hidden; background: var(--ocean); }
  svg { width: 100%; height: auto; touch-action: pan-y; }
  .zoomed { cursor: grab; touch-action: none; }
  .land { fill: var(--land); stroke: var(--coast); stroke-linejoin: round; }
  .border { fill: none; stroke: var(--coast); opacity: .55; }
  circle { fill: color-mix(in srgb, var(--beam) 22%, transparent); stroke: var(--beam); }
  .near { fill: color-mix(in srgb, var(--beam) 50%, transparent); }
  .mid { fill: var(--beam); stroke: none; }
  .tip { position: absolute; translate: -50% 0; display: grid; padding: 5px 10px; border-radius: 6px; background: var(--sheet); border: 1px solid var(--line); pointer-events: none; white-space: nowrap; }
  .zoom { position: absolute; right: 10px; bottom: 10px; display: grid; gap: 4px; }
  .zoom .btn { background: var(--sheet); }
</style>
