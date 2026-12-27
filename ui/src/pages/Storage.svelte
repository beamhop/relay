<script lang="ts">
  import Database from "../components/Database.svelte";
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import ServerForm from "../components/ServerForm.svelte";
  import StorageDialog from "../components/StorageDialog.svelte";
  import { get, post } from "../lib/api";
  import type { Field } from "../lib/fields";
  import { bytes, num, plural } from "../lib/format";
  import { href } from "../lib/router.svelte";
  import type { ServerView, Storage, StorageView } from "../lib/types";
  import { Action, copy, query } from "../lib/ui.svelte";

  // quicker while files are being moved
  let every = $state(30_000);
  const storage = query(["storage"], () => get<StorageView>("/storage"), () => every);
  $effect(() => void (every = storage.data?.move.running ? 1500 : 30_000));
  const server = query(["server"], () => get<ServerView>("/server"));
  const act = new Action();
  let changing = $state(false);
  const name = (s: Storage) => (s.kind === "disk" ? s.path : `${s.bucket} at ${s.endpoint.replace(/^https?:\/\//, "")}`);
  const FIELDS: Field[] = [
    { key: "blossom.enabled", type: "switch", label: "Media server", hint: "People can upload and open files. While it’s off, stored files are kept but can’t be opened." },
    { key: "blossom.uploadsPerMinutePerIp", type: "number", min: 0, label: "Uploads per minute and IP address", hint: "0 for no limit." },
    { key: "blossom.uploadsPerMinutePerPubkey", type: "number", min: 0, label: "Uploads per minute and person", hint: "0 for no limit." },
    { key: "blossom.maxConcurrentUploads", type: "number", min: 1, label: "Uploads at the same time" },
    { key: "blossom.maxConcurrentUploadsPerIp", type: "number", min: 0, label: "Of those, from one IP address", hint: "0 for no limit." },
  ];
  const move = (what: "move" | "stop") => act.run(() => post("/storage/" + what), { done: what === "move" ? "Moving files" : "Stopping", keys: ["storage"] });
</script>

<div class="page loose">
  <h1>Storage</h1>
  <Database />
  {#if storage.error && !storage.data}<Failed error={storage.error} retry={storage.reload} />
  {:else if !storage.data}<Loading />
  {:else}
    {const s = $derived(storage.data)}
    <section class="stack">
      <div class="head"><h2>Where files are kept</h2><button type="button" class="btn" disabled={s.move.running} onclick={() => (changing = true)}>Change…</button></div>
      <dl class="facts">
        <dt>Media server address</dt><dd class="any"><button type="button" class="link" title="Copy address" onclick={() => copy(s.url, "Address copied")}>{s.url}</button><p class="hint">People enter this in their Nostr client. It follows the relay’s address, set on the <a href={href("/server")}>Server</a> page.</p></dd>
        {#if s.main.kind === "disk"}
          <dt>Folder</dt><dd class="any">{s.main.path}</dd>
          {#if s.freeBytes !== null}<dt>Free space</dt><dd class="num">{bytes(s.freeBytes)}</dd>{/if}
        {:else}
          <dt>Bucket</dt><dd class="any">{s.main.bucket}</dd>
          <dt>Endpoint</dt><dd class="any">{s.main.endpoint}</dd>
          <dt>Region</dt><dd>{s.main.region}</dd>
          <dt>Access key id</dt><dd class="any">{s.main.accessKeyId}</dd>
          <dt>Public address</dt><dd class="any">{s.main.publicUrl || "None, files pass through the relay"}</dd>
        {/if}
        <dt>Stored</dt><dd class="num">{plural(s.files, "file")}, {bytes(s.bytes)}</dd>
      </dl>
      {#if s.old}
        <div class="note stack move">
          {#if s.move.running}
            <div class="row wrap"><p class="grow">Moving files from {name(s.old)}: {num(s.move.done)} of {num(s.move.total)}, {bytes(s.move.bytes)} copied</p><button type="button" class="btn sm" disabled={act.busy} onclick={() => move("stop")}>Stop</button></div>
            <progress max={Math.max(1, s.move.total)} value={s.move.done} aria-label="Files moved"></progress>
          {:else}
            <div class="row wrap"><p class="grow any">Some files are still in {name(s.old)} and are served from there. Keep it reachable until they’re moved.</p><button type="button" class="btn sm" disabled={act.busy} onclick={() => move("move")}>Move them now</button></div>
          {/if}
          {#if s.move.error}<p class="bad any">{s.move.failed ? `${plural(s.move.failed, "file")} couldn’t be moved. ` : ""}{s.move.error}</p>{/if}
        </div>
      {/if}
    </section>
    {#if server.data}<ServerForm server={server.data} sections={[{ title: "Uploads", fields: FIELDS }]} onsaved={(v) => (server.data = v)} />
    {:else if server.error}<Failed error={server.error} retry={server.reload} />{/if}
    <p class="dim">File types, size limits and quotas are in the <a href={href("/settings/blossom")}>media settings</a>.</p>
    {#if changing}<StorageDialog view={s} onclose={() => (changing = false)} />{/if}
  {/if}
</div>

<style>
  .move { display: grid; max-width: 820px; }
  progress { width: 100%; accent-color: var(--sea); }
</style>
