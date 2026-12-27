<script module lang="ts">
  const RANGES = { "1h": [3600, 60, "Last hour"], "24h": [86_400, 900, "Last 24 hours"], "7d": [604_800, 3600, "Last 7 days"], "30d": [2_592_000, 21_600, "Last 30 days"] } as const;
  type Range = keyof typeof RANGES;
</script>

<script lang="ts">
  import Bars from "../components/Bars.svelte";
  import Beam from "../components/Beam.svelte";
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import Strips, { type Strip } from "../components/Strips.svelte";
  import User from "../components/User.svelte";
  import { get, items } from "../lib/api";
  import { bytes, country, dateTime, duration, ms, now, num, percent, rate, short } from "../lib/format";
  import { live } from "../lib/live.svelte";
  import { kindLabel } from "../lib/nostr";
  import { href, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { GeoPoint, Profile, Snapshot } from "../lib/types";
  import { query } from "../lib/ui.svelte";

  const range = $derived((router.query.get("range") ?? "24h") in RANGES ? ((router.query.get("range") ?? "24h") as Range) : "24h");
  let table = $state(false);
  let metric = $state<"connections" | "events">("connections");

  const polled = query(["snapshot"], () => get<Snapshot>("/dashboard/snapshot"), () => (live.open ? undefined : 30_000));
  const s = $derived((live.open && live.snapshot) || polled.data);

  const SERIES: [string, string, (v: number) => string, boolean?][] = [
    ["connections", "Connections", short], ["events_in", "Events in", short, true], ["rejected", "Refused", short, true], ["events_out", "Events out", short, true],
    ["req", "Requests", short, true], ["req_latency_p95", "Request time, p95", ms], ["cpu", "CPU", percent], ["memory", "Memory", bytes],
    ["blobs_uploaded", "Files uploaded", short, true], ["blob_bytes_served", "Media served", bytes, true],
  ];
  const window_ = () => {
    const [len, step] = RANGES[range];
    const to = Math.ceil(now() / step) * step;
    return { from: to - len, to, step };
  };
  const every = () => (range === "1h" ? 60_000 : 300_000);
  const history = query(
    [], () => {
      const w = window_();
      return Promise.all(SERIES.map(([name, label, format, sum]) => get<{ points: Strip["points"] }>("/metrics/series", { name, ...w }).then((r): Strip => ({ name, label, format, sum, points: r.points ?? [] })))).then((strips) => ({ ...w, strips }));
    }, every,
  );
  const span = () => {
    const { from, to } = window_();
    return { from, to };
  };
  const kinds = query([], () => items<{ kind: number; count: number }>("/metrics/kinds", span()), every);
  const people = query([], () => items<{ pubkey: string; events: number; rejected: number; profile?: Profile }>("/metrics/top-pubkeys", { ...span(), limit: 10 }), every);
  const refused = query([], () => items<{ code: string; reason: string; count: number }>("/metrics/rejections", span()), every);
  const geo = query([], () => items<GeoPoint>("/metrics/geo", span()), every);

  const kindRows = $derived.by(() => {
    const all = [...(kinds.data ?? [])].sort((a, b) => b.count - a.count);
    const rest = all.slice(9).reduce((n, k) => n + k.count, 0);
    return [
      ...all.slice(0, 9).map((k) => ({ key: String(k.kind), label: kindLabel(k.kind), value: k.count, href: session.can("content.view") ? href(`/content?f=${encodeURIComponent(JSON.stringify({ kinds: [k.kind] }))}`) : undefined })),
      ...(rest ? [{ key: "rest", label: `${all.length - 9} other kinds`, value: rest }] : []),
    ];
  });
  const reasonRows = $derived(
    [...(refused.data ?? [])].sort((a, b) => b.count - a.count).slice(0, 10).map((r) => ({ key: `${r.code}|${r.reason}`, label: (r.reason.startsWith(`${r.code}:`) ? r.reason.slice(r.code.length + 1) : r.reason).trim() || r.code, note: r.code, value: r.count })),
  );
  const countries = $derived.by(() => {
    const m = new Map<string, number>();
    for (const p of geo.data ?? []) m.set(p.country, (m.get(p.country) ?? 0) + p[metric]);
    return [...m].filter(([, n]) => n).sort((a, b) => b[1] - a[1]).slice(0, 8).map(([c, value]) => ({ key: c, label: country(c), value }));
  });
  const times = $derived([...new Set(history.data?.strips.flatMap((x) => x.points.map((p) => p.t)) ?? [])].sort((a, b) => b - a).slice(0, 200));
  const lookups = $derived((history.data?.strips ?? []).map((x) => new Map(x.points.map((p) => [p.t, p.v]))));
</script>

<div class="page loose">
  <section class="now">
    <div class="beamhead">
      <h1 class="sr">Dashboard</h1>
      <div class="lead"><span class="big">{rate(s?.eventsInPerSec)}</span><span>events a second</span></div>
      <div class="lead"><span class={["mid", { bad: (s?.rejectedPerSec ?? 0) > 5 }]}>{rate(s?.rejectedPerSec)}</span><span>refused a second</span></div>
      <span class="state small dim">{live.open ? `One arc every two seconds. Running for ${duration(s?.uptimeSec)}` : "Reconnecting to the live stream…"}</span>
    </div>
    <Beam history={live.history} />
  </section>

  {#if polled.error && !s}<Failed error={polled.error} retry={polled.reload} />{/if}
  <dl class="readout">
    {#snippet cell(label: string, value: string, note = "", tone = "")}
      <div><dt>{label}</dt><dd><span class="fig {tone}">{value}</span>{#if note}<span class="dim small">{note}</span>{/if}</dd></div>
    {/snippet}
    {@render cell("Connections", num(s?.connections), `${num(s?.authedConnections)} signed in`)}
    {@render cell("Open subscriptions", num(s?.subscriptions))}
    {@render cell("Requests", `${rate(s?.reqPerSec)}/s`)}
    {@render cell("Events out", `${rate(s?.eventsOutPerSec)}/s`)}
    {@render cell("Request time", ms(s?.reqLatencyP50), `slowest 1%: ${ms(s?.reqLatencyP99)}`, (s?.reqLatencyP99 ?? 0) > 1000 ? "warn" : "")}
    {@render cell("Waiting to be stored", num(s?.writeQueue), "events", (s?.writeQueue ?? 0) > 1000 ? "warn" : "")}
    {@render cell("Stored events", short(s?.totalEvents), `${bytes(s?.dbBytes)} on disk`)}
    {@render cell("Media", bytes(s?.mediaBytes), `${num(s?.mediaCount)} files`)}
    {@render cell("Memory", bytes(s?.memoryPrivate), `${bytes(s?.memoryRss)} with cached data`)}
    {@render cell("CPU", percent(s?.cpuPercent), session.system ? `${session.system.cpus} ${session.system.cpus === 1 ? "core" : "cores"}` : "", (s?.cpuPercent ?? 0) > 85 * (session.system?.cpus ?? 1) ? "warn" : "")}
  </dl>

  <section class="stack">
    <div class="head">
      <h2>{RANGES[range][2]}</h2>
      <button type="button" class="link small" onclick={() => (table = !table)}>{table ? "Show as charts" : "Show as a table"}</button>
      <div class="seg" role="group" aria-label="Period">
        {#each Object.keys(RANGES) as r}<button type="button" aria-pressed={r === range} aria-label={RANGES[r as Range][2]} onclick={() => router.set({ range: r === "24h" ? undefined : r })}>{r}</button>{/each}
      </div>
    </div>
    {#if history.error}
      <Failed error={history.error} retry={history.reload} />
    {:else if !history.data}
      <Loading rows={8} height={56} />
    {:else if table}
      <div class="scroll">
        <table class="table num">
          <thead><tr><th>Time</th>{#each history.data.strips as x}<th class="r">{x.label}</th>{/each}</tr></thead>
          <tbody>{#each times as t}<tr><td class="nowrap">{dateTime(t)}</td>{#each history.data.strips as x, i}<td class="r nowrap">{lookups[i].has(t) ? x.format(lookups[i].get(t)!) : "–"}</td>{/each}</tr>{/each}</tbody>
        </table>
      </div>
    {:else}
      <div class={{ old: history.loading }}><Strips {...history.data} days={range === "7d" || range === "30d"} /></div>
    {/if}
  </section>

  <section class="stack">
    <div class="head">
      <h2>Where people connect from</h2>
      {#if session.system?.geoipEnabled}
        <div class="seg" role="group" aria-label="Show"><button type="button" aria-pressed={metric === "connections"} onclick={() => (metric = "connections")}>Connections</button><button type="button" aria-pressed={metric === "events"} onclick={() => (metric = "events")}>Events</button></div>
      {/if}
    </div>
    {#if session.system && !session.system.geoipEnabled}
      <p class="dim measure">The relay has no location database. Upload a GeoLite2 or DB-IP city file on the <a href={href("/server")}>Server</a> page to see countries here.</p>
    {:else if geo.error}
      <Failed error={geo.error} retry={geo.reload} />
    {:else}
      <div class="world">
        {#await import("../components/World.svelte") then { default: World }}<World points={geo.data ?? []} {metric} />{/await}
        <Bars rows={countries} format={short} empty={geo.data ? "Nobody with a known location in this period." : "Loading…"} />
      </div>
    {/if}
  </section>

  <div class="cols">
    <section class="stack"><h2>Events by kind</h2>{#if kinds.error}<Failed error={kinds.error} retry={kinds.reload} />{:else}<Bars rows={kindRows} format={short} empty={kinds.data ? "No events in this period." : "Loading…"} />{/if}</section>
    <section class="stack"><h2>Why events were refused</h2>{#if refused.error}<Failed error={refused.error} retry={refused.reload} />{:else}<Bars rows={reasonRows} format={short} empty={refused.data ? "Nothing was refused in this period." : "Loading…"} />{/if}</section>
  </div>

  <section class="stack">
    <h2>Most active people</h2>
    {#if people.error}
      <Failed error={people.error} retry={people.reload} />
    {:else if people.data?.length}
      <table class="table">
        <thead><tr><th>Person</th><th class="r">Events</th><th class="r">Refused</th></tr></thead>
        <tbody>{#each people.data as p (p.pubkey)}<tr><td><User pubkey={p.pubkey} profile={p.profile} size={28} /></td><td class="r num">{num(p.events)}</td><td class={["r num", { bad: p.rejected > 0 }]}>{num(p.rejected)}</td></tr>{/each}</tbody>
      </table>
    {:else}<p class="dim">{people.data ? "Nobody published in this period." : "Loading…"}</p>{/if}
  </section>
</div>

<style>
  .now { margin: -28px -36px 0; padding: 26px 36px 14px; background: var(--ocean); }
  .beamhead { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 30px; margin-bottom: 8px; }
  .lead { display: flex; align-items: baseline; gap: 9px; }
  .big { font-size: 48px; line-height: 1; font-weight: 700; min-width: 1.6ch; }
  .mid { font-size: 22px; font-weight: 700; }
  .state { margin-inline-start: auto; }
  .readout { display: grid; grid-template-columns: repeat(auto-fill, minmax(168px, 1fr)); gap: 20px 24px; }
  .readout dt { color: var(--dim); font-size: 13px; }
  .readout dd { display: grid; line-height: 1.35; }
  .fig { font-size: 21px; }
  .world { display: grid; grid-template-columns: minmax(0, 1fr) 240px; gap: 28px; align-items: start; }
  .scroll { overflow: auto; max-height: 520px; }
  .old { opacity: .6; }
  .measure { max-width: 68ch; }
  @media (max-width: 1080px) { .now { margin: -24px -24px 0; padding: 24px 24px 12px; } .world { grid-template-columns: 1fr; } }
  @media (max-width: 760px) {
    .now { margin: -18px -16px 0; padding: 14px 16px 10px; }
    .state { margin: 0; width: 100%; }
    .big { font-size: 40px; }
    .readout { grid-template-columns: 1fr 1fr; gap: 16px; }
  }
</style>
