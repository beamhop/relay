<script lang="ts">
  import { post, put } from "../lib/api";
  import type { Field, Values } from "../lib/fields";
  import { ms, num, plural } from "../lib/format";
  import { session } from "../lib/session.svelte";
  import type { StorageView } from "../lib/types";
  import { Action, message, refresh, toast, withReauth } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import Fields from "./Fields.svelte";

  let { view, onclose }: { view: StorageView; onclose: () => void } = $props();
  // what is used now is the starting point; the form is this dialog's own afterwards
  // svelte-ignore state_referenced_locally
  const now = view.main;
  let kind = $state<"disk" | "s3">(now.kind);
  // svelte-ignore state_referenced_locally
  let disk = $state.raw<Values>({ path: now.kind === "disk" ? now.path : view.defaultPath });
  let s3 = $state.raw<Values>(now.kind === "s3" ? { ...now, secretAccessKey: "" } : { endpoint: "", region: "auto", bucket: "", accessKeyId: "", secretAccessKey: "", publicUrl: "" });
  let move = $state(true);
  let result = $state<{ ok: boolean; text: string } | null>(null);
  const act = new Action();
  const DISK: Field[] = [{ key: "path", type: "text", label: "Folder on the server", placeholder: "/var/lib/beamhop/blobs", hint: "The full path. The relay must be allowed to write there." }];
  const S3: Field[] = $derived([
    { key: "endpoint", type: "url", label: "Endpoint", placeholder: "https://s3.eu-central-1.amazonaws.com", hint: "The provider’s S3 address, without the bucket." },
    { key: "bucket", type: "text", label: "Bucket" },
    { key: "region", type: "text", label: "Region", placeholder: "auto", hint: "Cloudflare R2 uses “auto”." },
    { key: "accessKeyId", type: "text", label: "Access key id" },
    { key: "secretAccessKey", type: "secret", label: "Secret access key", placeholder: now.kind === "s3" && now.secretSet ? "Leave empty to keep it" : "", hint: "Stored on the relay and never shown again." },
    { key: "publicUrl", type: "url", label: "Public address (optional)", optional: true, placeholder: "https://cdn.example.com", hint: "If the bucket can be read publicly, downloads are sent there and don’t pass through the relay." },
  ]);
  const chosen = $derived(kind === "disk" ? { kind, path: String(disk.path ?? "").trim() } : { kind, ...Object.fromEntries(S3.map((f) => [f.key, s3[f.key] ?? ""])), publicUrl: s3.publicUrl || null });
  const other = $derived(kind !== now.kind || (now.kind === "disk" ? disk.path !== now.path : s3.bucket !== now.bucket || s3.endpoint !== now.endpoint));

  async function test() {
    result = null;
    await act.run(async () => {
      try {
        const r = await post<{ ms: number }>("/storage/test", { storage: chosen });
        result = { ok: true, text: `Works. A test file was written, read and deleted in ${ms(r.ms)}.` };
      } catch (e) {
        result = { ok: false, text: message(e) };
      }
    });
  }
  async function save() {
    result = null;
    await act.run(async () => {
      try {
        const r = await withReauth(!!session.me?.hasPassword, (currentPassword) => put<StorageView>("/storage", { storage: chosen, move: other && move, currentPassword }));
        if (!r) return;
        toast("ok", r.old && r.move.running ? "Storage changed, files are being moved" : "Storage changed");
        refresh("storage", "media");
        onclose();
      } catch (e) {
        result = { ok: false, text: message(e) };
      }
    });
  }
</script>

<Dialog title="Change storage" text="Used for new uploads right away. Nothing changes unless a test file can be written there." wide {onclose} onsubmit={save}>
  <div class="seg kind" role="group" aria-label="Kind of storage">
    <button type="button" aria-pressed={kind === "disk"} onclick={() => { kind = "disk"; result = null; }}>Folder on the server</button>
    <button type="button" aria-pressed={kind === "s3"} onclick={() => { kind = "s3"; result = null; }}>S3-compatible bucket</button>
  </div>
  {#if kind === "disk"}<Fields fields={DISK} bind:values={disk} />{:else}<Fields fields={S3} bind:values={s3} />{/if}
  {#if other && view.files && !view.old}
    <label class="check"><input type="checkbox" bind:checked={move} /><span>Also move the {plural(view.files, "file")} already stored<span class="hint"><br />In the background; every file stays available meanwhile. Otherwise they keep being served from where they are.</span></span></label>
  {/if}
  {#if other && view.old}<p class="note">Some of the {num(view.files)} files are still in the previous storage. You can go back to it, but not to a third one before they’re moved.</p>{/if}
  {#if result}<p class={["note", { bad: !result.ok }]} role="status">{result.text}</p>{/if}
  {#snippet actions()}
    <button type="button" class="btn" disabled={act.busy} onclick={test}>Test</button>
    <button class="btn main" disabled={act.busy}>{act.busy ? "Working…" : "Use this storage"}</button>
  {/snippet}
</Dialog>

<style>
  .kind { justify-self: start; }
</style>
