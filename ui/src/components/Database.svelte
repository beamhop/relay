<script lang="ts">
  import { get, post, put } from "../lib/api";
  import { bytes, dateTime, duration, now, num, plural } from "../lib/format";
  import { session } from "../lib/session.svelte";
  import type { DatabaseView } from "../lib/types";
  import { Action, ask, query, toast, withReauth } from "../lib/ui.svelte";
  import DatabaseDialog from "./DatabaseDialog.svelte";
  import Failed from "./Failed.svelte";
  import Loading from "./Loading.svelte";

  // quicker while events are being copied
  let every = $state(30_000);
  const db = query(["database"], () => get<DatabaseView>("/database"), () => every);
  $effect(() => void (every = db.data?.move.running ? 1000 : db.data?.trouble ? 5000 : 30_000));
  const act = new Action();
  let changing = $state(false);
  const NAME = { postgres: "Postgres", builtin: "the built-in database" };
  const PHASE = { "": "", comparing: "Comparing the two databases", merging: "Taking over the events that are there", copying: "Copying events", indexing: "Making the indexes, which can take a while", finishing: "Switching over" };
  const TLS = { verified: "Encrypted, certificate checked", unverified: "Encrypted, but the certificate wasn’t checked. Add sslmode=verify-full to the address to insist on it.", none: "Not encrypted" };
  function left(m: DatabaseView["move"]) {
    const spent = now() - m.startedAt;
    return m.phase === "copying" && spent > 3 && m.done > 0 && m.total > m.done ? `, about ${duration(Math.max(1, Math.round((spent / m.done) * (m.total - m.done))))} left` : "";
  }
  async function send(body: Record<string, unknown>, done: string) {
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => put<DatabaseView>("/database", { ...body, currentPassword })));
    if (!r?.value) return;
    db.data = r.value;
    toast("ok", done);
  }
  async function back() {
    if (await ask({ title: "Go back to the built-in database?", text: "What changed since is copied over first. The relay keeps running, and the Postgres database stays as it is.", confirm: "Go back" })) await send({ to: "builtin" }, "Copying events");
  }
  async function giveUp(v: DatabaseView) {
    const text = `Use this only if the Postgres database is gone for good. The relay goes on with the copy it has here${v.copiedAt ? `, from ${dateTime(v.copiedAt)}` : ""}. Events stored since then are lost.`;
    if (await ask({ title: "Go on without Postgres?", text, confirm: "Use the older copy", danger: true })) await send({ to: "builtin", force: true }, "Using the built-in database");
  }
  const stop = () => act.run(() => post("/database/stop"), { done: "Stopping", keys: ["database"] });
</script>

<section class="stack">
  {#if db.error && !db.data}<h2>Where events are kept</h2><Failed error={db.error} retry={db.reload} />
  {:else if !db.data}<h2>Where events are kept</h2><Loading />
  {:else}
    {const v = $derived(db.data)}
    {const m = $derived(v.move)}
    {const remote = $derived(v.engine === "postgres")}
    <div class="head">
      <h2>Where events are kept</h2>
      <div class="row wrap">
        {#if remote}
          <button type="button" class="btn" disabled={m.running || act.busy} onclick={() => (changing = true)}>Connection…</button>
          <button type="button" class="btn" disabled={m.running || act.busy || !!v.trouble} onclick={back}>Use the built-in one…</button>
        {:else}<button type="button" class="btn" disabled={m.running || act.busy} onclick={() => (changing = true)}>Move to Postgres…</button>{/if}
      </div>
    </div>
    {#if v.trouble}
      <div class="note bad stack move" role="alert">
        <p class="any"><strong>The database can’t be reached.</strong> New events are refused and stored ones can’t be read until it’s back. The relay keeps trying. {v.trouble}</p>
        <div><button type="button" class="btn sm" disabled={act.busy} onclick={() => giveUp(v)}>Go on without it…</button></div>
      </div>
    {/if}
    <dl class="facts">
      <dt>Database</dt><dd>{remote ? "Postgres" : "Built-in (LMDB), in the data folder"}</dd>
      {#if remote && v.postgres}
        <dt>Address</dt><dd class="any">{v.postgres.url}</dd>
        <dt>Schema</dt><dd class="any">{v.postgres.schema}</dd>
        {#if v.postgres.tls && !v.trouble}<dt>Connection</dt><dd>{TLS[v.postgres.tls]}</dd>{/if}
      {/if}
      <dt>Stored</dt><dd class="num">{plural(v.events, "event")}, {bytes(v.bytes)}</dd>
      {#if remote}<dt>Copy on this server</dt><dd class="num">{plural(v.builtin.events, "event")}{v.copiedAt ? `, from ${dateTime(v.copiedAt)}` : ""}<p class="hint">Makes going back quick, and is brought up to date by every backup. It isn’t used otherwise.</p></dd>
      {:else if v.postgres && v.copiedAt}<dt>Copy in Postgres</dt><dd class="any">{v.postgres.url}<p class="hint">From {dateTime(v.copiedAt)}. Moving there again only copies what changed.</p></dd>{/if}
    </dl>
    {#if m.running}
      <div class="note stack move">
        <div class="row wrap">
          <p class="grow" role="status">{PHASE[m.phase]}{m.phase === "copying" || m.phase === "merging" ? `: ${num(m.done)} of ${num(m.total)}${left(m)}` : ""}</p>
          <button type="button" class="btn sm" disabled={act.busy || m.phase === "finishing"} onclick={stop}>Stop</button>
        </div>
        {#if m.phase === "copying" || m.phase === "merging"}<progress max={Math.max(1, m.total)} value={m.done} aria-label="Events copied"></progress>{:else}<progress aria-label="Working"></progress>{/if}
        <p class="hint">{m.switch ? `The relay goes on as usual and changes to ${m.to ? NAME[m.to] : ""} when everything is there.` : "The relay goes on with the database it has."}</p>
        {#if m.error}<p class="bad any">{m.error}</p>{/if}
      </div>
    {:else if m.error}
      <p class="note bad any move">The events couldn’t be copied: {m.error}. Nothing was lost; the relay goes on with the database it had, and trying again continues where this stopped.</p>
    {/if}
    {#if changing}<DatabaseDialog view={v} onsaved={(n) => (db.data = n)} onclose={() => (changing = false)} />{/if}
  {/if}
</section>

<style>
  .move { display: grid; max-width: 820px; }
  progress { width: 100%; accent-color: var(--sea); }
</style>
