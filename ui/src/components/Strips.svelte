<script module lang="ts">
  export interface Strip { name: string; label: string; format: (v: number) => string; points: { t: number; v: number }[]; sum?: boolean }
</script>

<script lang="ts">
  /**
   * A strip recorder: one narrow chart per metric on a shared time axis, each with its own scale. Pointing at any
   * strip (or using the arrow keys) reads every metric at that moment.
   */
  let { strips, from, to, days }: { strips: Strip[]; from: number; to: number; days: boolean } = $props();
  const H = 46;
  let width = $state(600);
  let at = $state<number | null>(null);

  const clock = (t: number, full = false) =>
    new Date(t * 1000).toLocaleString(undefined, days ? { month: "short", day: "numeric", ...(full && { hour: "2-digit", minute: "2-digit" }) } : { hour: "2-digit", minute: "2-digit", hour12: false });
  const times = $derived([...new Set(strips.flatMap((s) => s.points.map((p) => p.t)))].sort((a, b) => a - b));
  const x = (t: number) => ((t - from) / Math.max(1, to - from)) * width;
  const drawn = $derived(
    strips.map((s) => {
      const max = Math.max(...s.points.map((p) => p.v), 0);
      const y = (v: number) => H - 3 - (max ? (v / max) * (H - 9) : 0);
      const line = s.points.map((p, i) => `${i ? "L" : "M"}${x(p.t).toFixed(1)} ${y(p.v).toFixed(1)}`).join("");
      const first = s.points[0];
      const last = s.points.at(-1);
      const total = s.points.reduce((n, p) => n + p.v, 0);
      return {
        ...s, max, y, line, area: first && last ? `${line}L${x(last.t).toFixed(1)} ${H}L${x(first.t).toFixed(1)} ${H}z` : "",
        summary: !s.points.length ? "–" : s.sum ? s.format(total) : s.format(total / s.points.length), by: new Map(s.points.map((p) => [p.t, p.v])),
      };
    }),
  );
  const ticks = $derived.by(() => {
    // round local times, as many as fit
    const room = (to - from) / Math.max(2, Math.floor(width / 80));
    const step = [300, 600, 900, 1800, 3600, 7200, 10_800, 14_400, 21_600, 43_200, 86_400, 172_800, 432_000, 864_000].find((s) => s >= room) ?? 864_000;
    const zone = new Date(to * 1000).getTimezoneOffset() * 60;
    const out: number[] = [];
    for (let t = Math.ceil((from - zone) / step) * step + zone; t <= to; t += step) if (x(t) > 18 && x(t) < width - 18) out.push(t);
    return out;
  });
  const nearest = (t: number) => times.reduce((a, b) => (Math.abs(b - t) < Math.abs(a - t) ? b : a), times[0]);
  function point(e: PointerEvent) {
    const box = (e.currentTarget as Element).getBoundingClientRect();
    if (times.length) at = nearest(from + ((e.clientX - box.left) / box.width) * (to - from));
  }
  function keys(e: KeyboardEvent) {
    const d = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (!d || !times.length) return;
    e.preventDefault();
    const i = at === null ? times.length : times.indexOf(at);
    at = times[Math.max(0, Math.min(times.length - 1, i + d))];
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div class="strips" role="application" aria-label="History charts. Use the left and right arrow keys to read values." tabindex="0" onkeydown={keys} onblur={() => (at = null)}>
  <div class="when small dim" aria-live="polite">
    <span>{at === null ? "Totals and averages for the period" : `At ${clock(at, true)}`}</span>
  </div>
  {#each drawn as s (s.name)}
    <div class="strip">
      <div class="name">{s.label}</div>
      <div class={["value num", { now: at !== null }]}>{at === null ? s.summary : s.by.has(at) ? s.format(s.by.get(at)!) : "–"}<span class="dim small">{at === null ? (s.sum ? "total" : "average") : ""}</span></div>
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="plot" bind:clientWidth={width} onpointermove={point} onpointerdown={point} onpointerleave={() => (at = null)}>
        <svg {width} height={H} aria-hidden="true">
          <line x1="0" x2={width} y1={H - 0.5} y2={H - 0.5} class="base" />
          <path d={s.area} class="area" />
          <path d={s.line} class="line" />
          {#if at !== null}
            <line x1={x(at)} x2={x(at)} y1="0" y2={H} class="cross" />
            {#if s.by.has(at)}<circle cx={x(at)} cy={s.y(s.by.get(at)!)} r="4" class="dot" />{/if}
          {/if}
        </svg>
        {#if s.max}<span class="max small dim num">{s.format(s.max)}</span>{/if}
      </div>
    </div>
  {/each}
  <div class="strip axis small dim num"><span></span><span></span><div class="plot ticks">{#each ticks as t (t)}<span style:left="{x(t)}px">{clock(t)}</span>{/each}</div></div>
</div>

<style>
  .strips { outline-offset: 6px; }
  .strip { display: grid; grid-template-columns: 130px 108px minmax(0, 1fr); align-items: end; column-gap: 12px; padding-top: 10px; }
  .name { padding-bottom: 3px; }
  .value { padding-bottom: 1px; font-size: 16px; display: grid; line-height: 1.25; text-align: end; }
  .value .small { font-size: 11.5px; min-height: 14px; }
  .plot { position: relative; min-width: 0; overflow-x: clip; touch-action: pan-y; }
  .max { position: absolute; top: -9px; right: 0; padding: 0 3px; background: color-mix(in srgb, var(--sheet) 80%, transparent); font-size: 11.5px; pointer-events: none; }
  .base { stroke: var(--line); }
  .area { fill: var(--data); opacity: .12; }
  .line { fill: none; stroke: var(--data); stroke-width: 1.75; stroke-linejoin: round; stroke-linecap: round; }
  .cross { stroke: var(--dim); }
  .dot { fill: var(--data); stroke: var(--sheet); stroke-width: 2; }
  .axis { padding-top: 4px; }
  .ticks { height: 18px; }
  .ticks span { position: absolute; translate: -50% 0; white-space: nowrap; }
  @media (max-width: 760px) {
    .strip { grid-template-columns: 1fr auto; }
    .value { display: flex; gap: 5px; align-items: baseline; }
    .plot { grid-column: 1 / -1; }
    .max { right: auto; left: 0; top: -4px; }
    .axis > span { display: none; }
  }
</style>
