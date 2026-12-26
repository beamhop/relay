<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import Chips from "../components/Chips.svelte";
  import Dialog from "../components/Dialog.svelte";
  import Empty from "../components/Empty.svelte";
  import EventContent from "../components/EventContent.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import User from "../components/User.svelte";
  import { del, enc, items, post } from "../lib/api";
  import { country, device, duration, now, num, plural, rate } from "../lib/format";
  import { live } from "../lib/live.svelte";
  import { gist, kindLabel, kindName, shortNpub } from "../lib/nostr";
  import { router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Connection, StreamedEvent } from "../lib/types";
  import { Action, ask, copy, query } from "../lib/ui.svelte";

  const KEEP = 300;
  type Row = StreamedEvent & { key: number; at: number };
  const tab = $derived(session.can("connections.manage") && router.query.get("tab") === "connections" ? "connections" : "events");
  let paused = $state(false);
  let kinds = $state<number[]>([]);
  let status = $state<"all" | "accepted" | "rejected">("all");
  let rows = $state.raw<Row[]>([]);
  let shown = $state.raw<Row | null>(null);
  let buffer: Row[] = [];
  let seq = 0;

  $effect(() => {
    if (tab !== "events" || !session.can("content.view")) return;
    return live.watch(kinds, (e) => {
      buffer.push({ ...e, key: seq++, at: Date.now() });
      if (buffer.length > 2 * KEEP) buffer = buffer.slice(-KEEP);
    });
  });
  $effect(() => {
    if (paused) return;
    const t = setInterval(() => {
      if (!buffer.length) return;
      rows = [...buffer.reverse(), ...rows].slice(0, KEEP);
      buffer = [];
    }, 400);
    return () => clearInterval(t);
  });
  const seen = $derived(rows.filter((r) => (status === "all" || r.status === status) && (!kinds.length || kinds.includes(r.event.kind))));

  const conns = query(["connections"], () => (tab === "connections" ? items<Connection>("/connections") : undefined), () => (tab === "connections" ? 5000 : undefined));
  let find = $state("");
  const list = $derived(
    [...(conns.data ?? [])]
      .filter((c) => !find || `${c.ip} ${c.userAgent ?? ""} ${c.authedPubkeys.map(shortNpub).join(" ")} ${c.authedPubkeys.join(" ")}`.toLowerCase().includes(find.toLowerCase()))
      .sort((a, b) => a.connectedAt - b.connectedAt),
  );
  const act = new Action();
  const close = (c: Connection) => act.run(() => del(`/connections/${enc(c.id)}`), { done: "Disconnected", keys: ["connections"] });
  async function closeAll(ip: string) {
    const n = conns.data?.filter((c) => c.ip === ip).length ?? 0;
    if (await ask({ title: `Disconnect everything from ${ip}?`, text: `Closes ${plural(n, "connection")}. Clients can connect again; to keep them out, add an IP rule.`, confirm: "Disconnect", danger: true }))
      await act.run(() => post("/connections/disconnect", { ip }), { done: "Disconnected", keys: ["connections"] });
  }
</script>

<div class="page">
  <div class="head">
    <h1>Live</h1>
    {#if live.snapshot}<p class="dim num">{plural(live.snapshot.connections, "connection")}, {rate(live.snapshot.eventsInPerSec)} events a second</p>{/if}
  </div>
  {#if session.can("connections.manage")}
    <div class="tabs" role="tablist">
      <button role="tab" aria-selected={tab === "events"} onclick={() => router.set({ tab: undefined })}>Events</button>
      <button role="tab" aria-selected={tab === "connections"} onclick={() => router.set({ tab: "connections" })}>Connections</button>
    </div>
  {/if}

  {#if tab === "events"}
    <div class="row wrap">
      <div class="seg" role="group" aria-label="Show">
        {#each [["all", "All"], ["accepted", "Accepted"], ["rejected", "Refused"]] as const as [v, l]}<button type="button" aria-pressed={status === v} onclick={() => (status = v)}>{l}</button>{/each}
      </div>
      <div class="kinds"><Chips numeric label="Only these kinds" placeholder="All kinds, or type 1, 7…" show={kindName} bind:value={kinds} /></div>
      <button type="button" class="btn end" onclick={() => (paused = !paused)}><Icon name={paused ? "play" : "pause"} />{paused ? "Resume" : "Pause"}</button>
      <button type="button" class="btn plain" onclick={() => ((rows = []), (buffer = []))}>Clear</button>
    </div>
    {#if !seen.length}
      <Empty title={paused ? "Paused" : rows.length ? "No events match" : "Waiting for events"} text={rows.length ? `None of the last ${rows.length} events match these filters.` : "Events show up here as clients publish them."} />
    {:else}
      <ul class="list">
        {#each seen as r (r.key)}
          <li>
            <button type="button" class="ev" onclick={() => (shown = r)}>
              <Avatar pubkey={r.event.pubkey} size={24} />
              <span class="time num dim small">{new Date(r.at).toLocaleTimeString(undefined, { hour12: false })}</span>
              <span class="kind clip">{kindName(r.event.kind)}</span>
              <span class={["what clip", { bad: r.status === "rejected" }]}>{r.status === "rejected" ? `Refused: ${r.reason ?? "no reason"}` : gist(r.event)}</span>
              <span class="ip dim small mono clip">{r.ip ?? shortNpub(r.event.pubkey)}{#if r.country}{" "}{r.country}{/if}</span>
            </button>
          </li>
        {/each}
      </ul>
      <p class="dim small">Keeps the last {KEEP} events.</p>
    {/if}
  {:else}
    <div class="row wrap"><input class="input search" type="search" aria-label="Filter connections" placeholder="Address, client or npub" bind:value={find} />{#if conns.data}<span class="dim num">{list.length} of {conns.data.length}</span>{/if}</div>
    {#if conns.error}
      <Failed error={conns.error} retry={conns.reload} />
    {:else if !conns.data}
      <Loading />
    {:else if !list.length}
      <Empty title={conns.data.length ? "No connections match" : "Nobody is connected"} />
    {:else}
      <ul class="list">
        {#each list as c (c.id)}
          <li class="item conn">
            <div><span class="mono strong any">{c.ip}</span>{#if c.geo}<span class="dim small"><br />{c.geo.city ? `${c.geo.city}, ` : ""}{country(c.geo.country)}</span>{/if}</div>
            <div class="any"><span title={c.userAgent}>{device(c.userAgent)}</span>{#each c.authedPubkeys as p (p)}<br /><User pubkey={p} size={18} />{/each}</div>
            <div class="num small dim">{plural(c.subscriptions, "subscription")}<br />{num(c.messagesIn)} in, {num(c.messagesOut)} out<br />{duration(now() - c.connectedAt / 1000)}</div>
            <div class="row"><button type="button" class="btn sm" disabled={act.busy} onclick={() => close(c)}>Disconnect</button><button type="button" class="btn sm plain" disabled={act.busy} onclick={() => closeAll(c.ip)}>All from here</button></div>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</div>

{#if shown}
  {const e = $derived(shown)}
  <Dialog wide title={kindLabel(e.event.kind)} onclose={() => (shown = null)}>
    <div class="row wrap"><User pubkey={e.event.pubkey} />{#if e.ip}<span class="mono dim">{e.ip}{e.country ? `, ${country(e.country)}` : ""}</span>{/if}</div>
    {#if e.status === "rejected"}<p class="note bad">Refused: {e.reason ?? "no reason given"}</p>{/if}
    <EventContent event={e.event} />
    <pre class="note small">{JSON.stringify(e.event, null, 2)}</pre>
    {#snippet actions()}<button type="button" class="btn" onclick={() => copy(JSON.stringify(e.event), "JSON copied")}>Copy JSON</button>{/snippet}
  </Dialog>
{/if}

<style>
  .kinds { min-width: min(260px, 100%); flex: 0 1 320px; }
  .search { max-width: 340px; }
  .ev { display: grid; grid-template-columns: 24px 66px 130px minmax(0, 1fr) minmax(0, 170px); gap: 12px; align-items: center; width: 100%; padding: 6px 0; border: 0; background: none; text-align: start; }
  .ev:hover { background: var(--well); }
  .ip { text-align: end; }
  .conn { display: grid; grid-template-columns: minmax(150px, 1fr) minmax(0, 1.3fr) minmax(130px, .8fr) auto; gap: 8px 20px; align-items: center; }
  @media (max-width: 760px) {
    .kinds { flex: 1 1 100%; }
    .btn.end { margin: 0; }
    .ev { grid-template-columns: 24px auto minmax(0, 1fr); gap: 2px 10px; padding: 8px 0; }
    .what { grid-column: 2 / -1; }
    .ip { display: none; }
    .kind { font-weight: 700; }
    .conn { grid-template-columns: 1fr 1fr; align-items: start; }
    .conn > :nth-child(4) { grid-column: 1 / -1; }
  }
</style>
