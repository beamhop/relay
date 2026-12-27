<script lang="ts">
  import { API, del, get, post, upload } from "../lib/api";
  import { readHeader, type BackupHeader } from "../lib/backup";
  import { ago, bytes, dateTime, plural } from "../lib/format";
  import { shortNpub } from "../lib/nostr";
  import { session } from "../lib/session.svelte";
  import type { BackupJob, ServerView } from "../lib/types";
  import { Action, ask, message, query, withReauth } from "../lib/ui.svelte";
  import DailyBackup from "./DailyBackup.svelte";
  import Dialog from "./Dialog.svelte";

  let { server, onchange }: { server: ServerView; onchange: (v: ServerView) => void } = $props();
  const act = new Action();
  let every = $state(30_000);
  const job = query(["backup"], () => get<BackupJob>("/server/backup"), () => every);
  $effect(() => void (every = job.data?.running ? 1000 : 30_000));
  const left = $derived(job.data?.left);

  // ---------------------------------------------------------------- making one
  let making = $state(false);
  let encrypt = $state(true);
  let pass = $state("");
  let again = $state("");
  const good = $derived(!encrypt || (pass.length >= 8 && pass === again));
  async function make() {
    if (!good) return;
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => post<BackupJob>("/server/backup", { passphrase: encrypt ? pass : undefined, currentPassword })));
    if (!r?.value) return;
    [job.data, making, pass, again] = [r.value, false, "", ""];
  }

  // ---------------------------------------------------------------- restoring
  let file = $state<HTMLInputElement>()!;
  let picked = $state.raw<{ file: File; head: BackupHeader } | null>(null);
  let secret = $state("");
  let address = $state<"keep" | "here">("keep");
  let error = $state("");
  let step = $state<"ask" | "sending" | "restarting" | "done">("ask");
  let notes = $state.raw<string[]>([]);
  async function pick(f: File | undefined) {
    file.value = "";
    if (!f) return;
    const r = await act.run(() => readHeader(f));
    if (r) [picked, secret, error, step, notes, address] = [{ file: f, head: r.value }, "", "", "ask", [], r.value.url ? "keep" : "here"];
  }
  const moves = $derived(!!picked?.head.url && picked.head.url !== server.url);
  async function restore() {
    if (!picked || step !== "ask") return;
    error = "";
    try {
      const t = await withReauth(!!session.me?.hasPassword, (currentPassword) => post<{ id: string }>("/server/restore", { passphrase: secret, address: moves ? address : "keep", currentPassword }));
      if (!t) return;
      step = "sending";
      notes = (await upload<{ notes: string[] }>(`/server/restore/${t.id}`, picked.file)).notes;
      step = "restarting";
      // first it goes away, then the new one answers
      const t0 = Date.now();
      await new Promise((r) => setTimeout(r, 2500));
      while (Date.now() - t0 < 120_000 && !(await fetch("/health", { cache: "no-store" }).then((r) => r.ok, () => false))) await new Promise((r) => setTimeout(r, 1000));
      step = "done";
    } catch (e) {
      [error, step] = [message(e), "ask"];
    }
  }
  async function forget() {
    if (!(await ask({ title: "Delete the data from before the restore?", text: "You then can’t go back to it.", confirm: "Delete", danger: true }))) return;
    const r = await act.run(() => del<ServerView>("/server/restore"), { done: "Deleted" });
    if (r) onchange(r.value);
  }
</script>

<section class="stack">
  <h2>Backup and restore</h2>
  <p class="dim measure">A backup is one file with everything needed to go on with this relay on another server: events, people, settings, passwords, groups, plugins and the relay’s own key. Uploaded media files are not included.</p>
  {#if left?.files}
    <p class="note measure">
      {#if left.storage === "disk"}{plural(left.files, "file")} ({bytes(left.bytes)}) {left.files === 1 ? "is" : "are"} on this server’s disk; copy the folder shown under Storage yourself.
      {:else}Uploaded files stay in your bucket, and a restored relay keeps using it.{/if}
    </p>
  {/if}
  <ul class="list">
    <li class="item row wrap">
      <div class="grow"><p>Make a backup</p>
        <p class="hint" role="status">
          {#if job.data?.running}Working: {bytes(job.data.done)} of about {bytes(job.data.total)}
          {:else if job.data?.error}<span class="bad">{job.data.error}</span>
          {:else if job.data?.url}Ready, {bytes(job.data.size ?? 0)}. Can be downloaded once, within an hour.
          {:else}The relay goes on working meanwhile.{/if}
        </p></div>
      {#if job.data?.url}<a class="btn sm main" href="{API}/server/backup/{job.data.id}" download onclick={() => setTimeout(job.reload, 1500)}>Download</a>{/if}
      <button type="button" class="btn sm" disabled={act.busy || job.data?.running} onclick={() => (making = true)}>{job.data?.running ? "Working…" : "Back up…"}</button>
    </li>
    <DailyBackup />
    <li class="item row wrap">
      <div class="grow"><p>Restore a backup</p><p class="hint">Replaces everything on this relay and restarts it. For very large ones, use <code>beamhop restore</code> on the server.</p></div>
      <button type="button" class="btn sm" disabled={act.busy} onclick={() => file.click()}>Choose file…</button><input type="file" accept=".beamhop" hidden aria-label="Backup file" bind:this={file} onchange={() => pick(file.files?.[0])} />
    </li>
    {#if server.beforeRestore}
      <li class="item row wrap"><div class="grow"><p>Data from before the restore</p><p class="hint">Kept in <code class="any">{server.fixed.dataDir}/before-restore</code> in case you need it back.</p></div><button type="button" class="btn sm" disabled={act.busy} onclick={forget}>Delete</button></li>
    {/if}
  </ul>
</section>

{#if making}
  <Dialog title="Make a backup" text="It contains the relay’s key, storage keys and password hashes, so whoever has it could take over the relay. Uploaded media files are not included." onclose={() => (making = false)} onsubmit={make}>
    <label class="check"><input type="checkbox" bind:checked={encrypt} /><span>Protect it with a passphrase<span class="hint"><br />Without the passphrase nobody can restore it, including you.</span></span></label>
    {#if encrypt}
      <div class="field"><label for="bp">Passphrase</label><input id="bp" class="input" type="password" autocomplete="new-password" data-focus bind:value={pass} /><p class="hint">At least 8 characters.</p></div>
      <div class="field"><label for="bp2">Passphrase again</label><input id="bp2" class="input" type="password" autocomplete="new-password" aria-invalid={!!again && pass !== again} bind:value={again} />{#if again && pass !== again}<p class="hint bad">The passphrases don’t match.</p>{/if}</div>
    {/if}
    {#snippet actions()}<button class="btn main" disabled={!good || act.busy}>Make backup</button>{/snippet}
  </Dialog>
{/if}

{#if picked}
  {const h = $derived(picked.head)}
  <Dialog title={step === "done" ? "Restored" : `Restore “${h.name}”?`} wide onclose={() => (step === "done" ? location.reload() : step === "ask" && (picked = null))} onsubmit={() => (step === "done" ? location.reload() : restore())}>
    {#if step === "done"}
      <p>This server now goes on as “{h.name}”. Sign in again to continue.</p>
      {#if notes.length}<ul class="stack notes">{#each notes as n (n)}<li class="note any">{n}</li>{/each}</ul>{/if}
    {:else}
      <dl class="facts">
        <dt>Made</dt><dd title={dateTime(h.createdAt)}>{ago(h.createdAt)}, version {h.version}</dd>
        <dt>Relay key</dt><dd class="mono small">{shortNpub(h.relay)}</dd>
        {#if h.url}<dt>Address</dt><dd class="any">{h.url}</dd>{/if}
        <dt>Events</dt><dd class="num">{plural(h.events, "event")}</dd>
      </dl>
      <p class="note warn">This replaces everything here{server.events ? `, including ${plural(server.events, "event")}` : ""}. The current data is kept aside until you delete it.</p>
      {#if h.files}<p class="note any">{h.storage === "s3" ? `Uploaded files stay in the bucket ${h.place} and keep working.` : `The backup doesn’t include ${plural(h.files, "uploaded file")} (${bytes(h.fileBytes)}). Copy ${h.place} from the old server afterwards.`}</p>{/if}
      {#if moves}
        <fieldset class="stack"><legend class="label">Address of the relay</legend>
          <label class="check"><input type="radio" value="keep" bind:group={address} /><span class="any">Keep {h.url}<span class="hint"><br />You point that name to this server. Nobody has to change anything.</span></span></label>
          <label class="check"><input type="radio" value="here" bind:group={address} /><span class="any">Use {server.url}<span class="hint"><br />People have to add the new address to their apps. Passkeys and agents’ sign-ins have to be set up again.</span></span></label>
        </fieldset>
      {/if}
      {#if h.salt}<div class="field"><label for="rp">Passphrase of the backup</label><input id="rp" class="input" type="password" autocomplete="off" data-focus bind:value={secret} /></div>{/if}
      {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {/if}
    {#snippet actions()}
      {#if step === "done"}<button class="btn main">Sign in</button>
      {:else}<button class="btn danger main" disabled={step !== "ask" || (!!h.salt && !secret)}>{{ ask: "Restore", sending: "Uploading and checking…", restarting: "Restarting…" }[step]}</button>{/if}
    {/snippet}
  </Dialog>
{/if}

<style>
  .measure { max-width: 72ch; }
  .list { max-width: 820px; }
  legend { margin-bottom: 8px; }
</style>
