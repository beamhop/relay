<script lang="ts">
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import ServerForm from "../components/ServerForm.svelte";
  import User from "../components/User.svelte";
  import { API, del, get, items, post, upload } from "../lib/api";
  import type { Field } from "../lib/fields";
  import { bytes, date, dateTime, plural } from "../lib/format";
  import { session } from "../lib/session.svelte";
  import type { LogLine, ServerView } from "../lib/types";
  import { Action, ask, query, withReauth } from "../lib/ui.svelte";

  const server = query(["server"], () => get<ServerView>("/server"));
  const lines = query(["log"], () => items<LogLine>("/server/log"), () => 10_000);
  const act = new Action();
  let file = $state<HTMLInputElement>()!;
  const sections = $derived<{ title: string; text?: string; fields: Field[] }[]>([
    { title: "Address", fields: [{ key: "publicUrl", type: "url", label: "Public address", placeholder: "https://relay.example.com", hint: "How the relay is reached from outside. Used for media links, invites, passkeys and signing in." }] },
    { title: "Behind a proxy", text: "Lets the relay see visitors’ real addresses when nginx, Caddy or Cloudflare is in front of it.", fields: [
      { key: "trustProxy", type: "switch", label: "Take the visitor’s address from the proxy", hint: "Only turn this on if everyone comes through a proxy; otherwise people can fake their address." },
      { key: "proxyIpHeader", type: "text", label: "Header with the address", placeholder: "x-forwarded-for", hint: "Cloudflare: cf-connecting-ip" },
      { key: "trustedProxies", type: "list", label: "Addresses of the proxies", placeholder: "10.0.0.0/8", hint: "The header is only believed when it comes from one of these." },
    ] },
    { title: "Metrics", fields: [
      { key: "prometheus", type: "switch", label: "Offer metrics at /metrics", hint: "For Prometheus and similar tools." },
      { key: "metricsToken", type: "secret", label: "Access token", placeholder: server.data?.metricsTokenSet ? "Set. Type a new one to replace it" : "At least 16 characters", hint: "What a tool must send to read the metrics." },
      { key: "metricsRetentionDays", type: "number", min: 1, unit: "days", label: "Keep the dashboard’s history for" },
    ] },
    { title: "Log and notifications", fields: [
      { key: "logLevel", type: "select", label: "Log", options: [["debug", "Everything"], ["info", "Normal"], ["warn", "Warnings and errors"], ["error", "Errors only"]].map(([value, label]) => ({ value, label })) },
      { key: "logFormat", type: "select", label: "Log format", options: [{ value: "text", label: "Text" }, { value: "json", label: "JSON" }] },
      { key: "pushSubject", type: "text", label: "Contact for push services", placeholder: "mailto:you@example.com", hint: "Apple and Google may write there if notifications cause trouble. Empty: the relay’s address." },
    ] },
  ]);
  async function geoip(f: File | undefined) {
    if (f) {
      const r = await act.run(() => upload<ServerView>("/server/geoip", f), { done: "Location database in use", keys: ["system"] });
      if (r) server.data = r.value;
    }
    file.value = "";
  }
  async function dropGeoip() {
    if (!(await ask({ title: "Remove the uploaded location database?", confirm: "Remove", danger: true }))) return;
    const r = await act.run(() => del<ServerView>("/server/geoip"), { done: "Removed", keys: ["system"] });
    if (r) server.data = r.value;
  }
  const run = (task: string, done: (r: { deleted?: number }) => string) => act.run(() => post<{ deleted?: number }>("/server/run", { task }), { done, keys: ["system"] });
  async function backup() {
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => post<{ id: string; size: number }>("/server/backup", { currentPassword })), { done: (r) => (r ? `Backup of ${bytes(r.size)} ready` : undefined) });
    if (r?.value) location.href = `${API}/server/backup/${r.value.id}`;
  }
</script>

<div class="page loose">
  <h1>Server</h1>
  {#if server.error && !server.data}<Failed error={server.error} retry={server.reload} />
  {:else if !server.data}<Loading />
  {:else}
    {const s = $derived(server.data)}
    <p class="dim">Changes take effect right away, without a restart.</p>
    <ServerForm server={s} {sections} onsaved={(v) => (server.data = v)} />

    <section class="stack">
      <h2>Upkeep</h2>
      <ul class="list">
        <li class="item row wrap"><div class="grow"><p>Location database</p><p class="hint">{s.geoip.enabled ? `${s.geoip.type}, from ${date(s.geoip.built)}${s.geoip.uploaded ? "" : ", set in the configuration"}.` : "None, so countries aren’t shown."} Upload a GeoLite2 or DB-IP city file (.mmdb).</p></div>
          {#if s.geoip.uploaded}<button type="button" class="btn sm danger" disabled={act.busy} onclick={dropGeoip}>Remove</button>{/if}
          <button type="button" class="btn sm" disabled={act.busy} onclick={() => file.click()}>Upload…</button><input type="file" accept=".mmdb" hidden aria-label="Location database" bind:this={file} onchange={() => geoip(file.files?.[0])} /></li>
        <li class="item row wrap"><div class="grow"><p>Backup</p><p class="hint">Downloads a copy of the database: events, users and settings, including secrets such as storage keys. Uploaded files aren’t part of it. To restore, stop the relay and put it in the data folder as <code>db/data.mdb</code>.</p></div><button type="button" class="btn sm" disabled={act.busy} onclick={backup}>Download</button></li>
        <li class="item row wrap"><div class="grow"><p>Retention rules</p><p class="hint">Applied regularly by themselves.</p></div><button type="button" class="btn sm" disabled={act.busy} onclick={() => run("retention", (r) => `${plural(r.deleted ?? 0, "event")} deleted`)}>Apply now</button></li>
        <li class="item row wrap"><div class="grow"><p>Search index</p><p class="hint">Rebuild it if search misses events. Results are incomplete until it’s done.</p></div><button type="button" class="btn sm" disabled={act.busy} onclick={() => run("search", () => "Rebuilding the search index")}>Rebuild</button></li>
      </ul>
    </section>

    <section class="stack">
      <h2>Log</h2>
      {#if lines.error && !lines.data}<Failed error={lines.error} retry={lines.reload} />
      {:else if !lines.data?.length}<p class="dim">Nothing yet.</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <ol class="log mono small" tabindex="0" aria-label="Latest log lines">{#each lines.data as l, i (i)}<li class={{ bad: l.level === "error", warn: l.level === "warn" }}><span class="dim">{dateTime(l.at / 1000)}</span> {l.text}</li>{/each}</ol>
      {/if}
    </section>

    <section class="stack">
      <h2>Only in the configuration</h2>
      <p class="dim">These are needed before the relay starts, so they’re set with its configuration file or variables and need a restart.</p>
      <dl class="facts">
        <dt>Listens on</dt><dd class="num any">{s.fixed.host}:{s.fixed.port}</dd>
        <dt>Data folder</dt><dd class="any">{s.fixed.dataDir}</dd>
        <dt>Threads</dt><dd class="num">{s.fixed.workers || "Automatic"} for connections, {s.fixed.queryThreads || "automatic"} for queries</dd>
        <dt>Largest database</dt><dd class="num">{s.fixed.dbMaxGib} GB</dd>
        <dt>Owners</dt><dd class="stack">{#each s.fixed.owners as pubkey (pubkey)}<User {pubkey} size={22} />{:else}None{/each}</dd>
      </dl>
    </section>
  {/if}
</div>

<style>
  .list, .log { max-width: 820px; }
  .log { max-height: 320px; overflow: auto; padding: 10px 12px; border-radius: 7px; background: var(--well); }
  .log li { overflow-wrap: anywhere; }
</style>
