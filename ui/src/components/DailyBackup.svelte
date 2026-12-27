<script lang="ts">
  import { API, get, post, put } from "../lib/api";
  import type { Field, Values } from "../lib/fields";
  import { ago, bytes, dateTime } from "../lib/format";
  import { session } from "../lib/session.svelte";
  import type { DailyBackups, StorageView } from "../lib/types";
  import { Action, message, query, toast, withReauth } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import Fields from "./Fields.svelte";

  const act = new Action();
  let every = $state(60_000);
  const daily = query(["backups"], () => get<DailyBackups>("/server/backups"), () => every);
  $effect(() => void (every = daily.data?.progress.running ? 1500 : 60_000));

  // times are kept in UTC and shown as this browser's
  const local = (minute: number) => {
    const d = new Date();
    d.setUTCHours(0, minute, 0, 0);
    return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  };
  const utc = (time: string) => {
    const d = new Date();
    const [h, m] = time.split(":").map(Number);
    d.setHours(h, m, 0, 0);
    return d.getUTCHours() * 60 + d.getUTCMinutes();
  };

  let open = $state(false);
  let s3 = $state.raw<Values>({});
  let time = $state("03:30");
  let keep = $state(7);
  let pass = $state("");
  let again = $state("");
  let error = $state("");
  let known = $state(false);
  const FIELDS: Field[] = $derived([
    { key: "endpoint", type: "url", label: "Endpoint", placeholder: "https://s3.eu-central-1.amazonaws.com", hint: "The provider’s S3 address, without the bucket." },
    { key: "bucket", type: "text", label: "Bucket", hint: "Better a private one that isn’t used for uploads." },
    { key: "region", type: "text", label: "Region", placeholder: "auto", hint: "Cloudflare R2 uses “auto”." },
    { key: "accessKeyId", type: "text", label: "Access key id" },
    { key: "secretAccessKey", type: "secret", label: "Secret access key", placeholder: known ? "Leave empty to keep it" : "" },
  ]);
  async function edit() {
    const d = daily.data!;
    let from: Values = d.s3;
    known = d.s3.secretSet;
    if (!d.s3.bucket) {
      // the account media is stored with, if there is one, with another bucket
      const m = await get<StorageView>("/storage").then((s) => s.main, () => null);
      if (m?.kind === "s3") [from, known] = [{ ...m, bucket: "" }, true];
    }
    s3 = { endpoint: from.endpoint ?? "", region: from.region || "auto", bucket: from.bucket ?? "", accessKeyId: from.accessKeyId ?? "", secretAccessKey: "" };
    [time, keep, pass, again, error, open] = [d.s3.bucket ? local(d.minute) : "03:30", d.keep, "", "", "", true];
  }
  const good = $derived(!!time && keep >= 1 && (pass ? pass.length >= 8 && pass === again : !!daily.data?.passphraseSet));
  async function save() {
    if (!good) return;
    error = "";
    await act.run(async () => {
      try {
        const r = await withReauth(!!session.me?.hasPassword, (currentPassword) => put<DailyBackups>("/server/backups", { enabled: true, minute: utc(time), keep, s3, passphrase: pass || undefined, currentPassword }));
        if (!r) return;
        daily.data = r;
        open = false;
        toast("ok", "Daily backups are on");
      } catch (e) {
        error = message(e);
      }
    });
  }
  async function off() {
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => put<DailyBackups>("/server/backups", { enabled: false, currentPassword })), { done: (r) => (r ? "Daily backups are off. Those already stored stay there." : undefined) });
    if (r?.value) daily.data = r.value;
  }
  const run = async () => {
    const r = await act.run(() => post<DailyBackups>("/server/backups"));
    if (r) daily.data = r.value;
  };
</script>

{#if daily.data}
  {const d = $derived(daily.data)}
  <li class="item stack">
    <div class="row wrap">
      <div class="grow"><p>Daily backup to an S3 bucket</p>
        <p class="hint any" role="status">
          {#if d.progress.running}Working: {bytes(d.progress.done)} of about {bytes(d.progress.total)}
          {:else if d.enabled}Every day at {local(d.minute)} to {d.s3.bucket}, next {dateTime(d.nextAt)}. The newest {d.keep} are kept.
          {:else}Off. Backups are encrypted before they leave this server.{/if}
        </p>
        {#if d.error && !d.progress.running}<p class="bad small any">The last one failed{d.triedAt ? ` ${ago(d.triedAt)}` : ""}: {d.error}</p>{/if}
      </div>
      {#if d.enabled || d.items.length}<button type="button" class="btn sm" disabled={act.busy || d.progress.running} onclick={run}>Run now</button>{/if}
      {#if d.enabled}<button type="button" class="btn sm" disabled={act.busy} onclick={off}>Turn off</button>{/if}
      <button type="button" class="btn sm" disabled={act.busy} onclick={edit}>{d.enabled ? "Change…" : "Set up…"}</button>
    </div>
    {#if d.items.length}
      <details><summary class="small dim">Stored backups ({d.items.length})</summary>
        <ul class="stack tight stored">{#each d.items as b (b.key)}<li class="row small"><span class="grow num">{dateTime(b.at)}</span><span class="dim num">{bytes(b.size)}</span><a href="{API}/server/backups/{b.at}" download>Download</a></li>{/each}</ul>
      </details>
    {/if}
  </li>
{/if}

{#if open}
  <Dialog title="Daily backup" text="Everything but uploaded media files, encrypted, once a day. If one fails, admins with notifications are told and it’s tried again every hour." wide onclose={() => (open = false)} onsubmit={save}>
    <Fields fields={FIELDS} bind:values={s3} />
    <div class="fields">
      <div class="field"><label for="dt">Time</label><input id="dt" class="input" type="time" required bind:value={time} /><p class="hint">In your time zone.</p></div>
      <div class="field"><label for="dk">How many to keep</label><input id="dk" class="input" type="number" min="1" max="365" required bind:value={keep} /><p class="hint">Older ones made by this relay are deleted.</p></div>
    </div>
    <div class="fields">
      <div class="field"><label for="dp">Passphrase</label><input id="dp" class="input" type="password" autocomplete="new-password" placeholder={daily.data?.passphraseSet ? "Leave empty to keep it" : ""} bind:value={pass} /><p class="hint">At least 8 characters.</p></div>
      <div class="field"><label for="dp2">Passphrase again</label><input id="dp2" class="input" type="password" autocomplete="new-password" aria-invalid={!!again && pass !== again} bind:value={again} />{#if again && pass !== again}<p class="hint bad">The passphrases don’t match.</p>{/if}</div>
    </div>
    <p class="note warn">Keep the passphrase somewhere other than this server. Without it, no backup can be restored.</p>
    {#if error}<p class="note bad any" role="alert">{error}</p>{/if}
    {#snippet actions()}<button class="btn main" disabled={!good || act.busy}>{act.busy ? "Trying the bucket…" : "Save"}</button>{/snippet}
  </Dialog>
{/if}

<style>
  .stored { padding-top: 8px; max-width: 560px; }
</style>
