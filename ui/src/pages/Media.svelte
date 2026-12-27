<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import MediaGrid from "../components/MediaGrid.svelte";
  import Pages from "../components/Pages.svelte";
  import SelectBar from "../components/SelectBar.svelte";
  import { del, enc, get, items, post } from "../lib/api";
  import { ago, bytes, dateTime, num, plural } from "../lib/format";
  import { nameOf, parsePubkey, shortNpub } from "../lib/nostr";
  import { href, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Blob, BlockedBlob, MediaStats, Paged } from "../lib/types";
  import { Action, ask, offsetPage, pages, query, selection, toast } from "../lib/ui.svelte";

  const q = $derived(Object.fromEntries(["status", "type", "pubkey"].map((k) => [k, router.query.get(k) ?? undefined])));
  const list = pages(["media"], (b: Blob) => b.sha256, (offset: number | undefined, signal) => get<Paged<Blob>>("/media", { ...q, limit: 48, offset: offset ?? 0 }, signal).then((r) => offsetPage(r, offset)));
  const stats = query(["media"], () => get<MediaStats>("/media/stats"));
  const mod = $derived(session.can("media.moderate"));
  const picked = selection(() => list.items.map((b) => b.sha256));
  const act = new Action();
  let blocked = $state(false);
  const blocklist = query(["media"], () => (blocked ? items<BlockedBlob>("/media/blocklist") : undefined));
  let ownerBad = $state(false);
  // types beyond the first four are one group
  const types = $derived.by(() => {
    const all = [...(stats.data?.byType ?? [])].sort((a, b) => b.bytes - a.bytes);
    const rest = all.slice(4).reduce((n, t) => n + t.bytes, 0);
    return [...all.slice(0, 4), ...(rest ? [{ type: "other", bytes: rest }] : [])];
  });

  async function bulk(action: "approve" | "block" | "delete") {
    const n = plural(picked.size, "file");
    if (action !== "approve" && !(await ask({ title: `${action === "block" ? "Block" : "Delete"} ${n}?`, text: action === "block" ? "They stay stored but nobody can open them." : "This can’t be undone.", confirm: action === "block" ? "Block" : "Delete", danger: true }))) return;
    const r = await act.run(() => post<{ ok: number; failed: { error: string }[] }>("/media/bulk", { sha256s: picked.ids, action }), { keys: ["media"] });
    if (!r) return;
    const { ok, failed } = r.value;
    toast(failed.length ? "warn" : "ok", `${plural(ok, "file")} ${{ approve: "approved", block: "blocked", delete: "deleted" }[action]}`, { text: failed.length ? `${failed.length} failed: ${failed[0].error}` : undefined });
    picked.clear();
  }
  let hash = $state("");
  async function blockHash() {
    const sha256 = hash.trim().toLowerCase();
    if (/^[0-9a-f]{64}$/.test(sha256) && (await act.run(() => post("/media/blocklist", { sha256 }), { done: "File blocked", keys: ["media"] }))) hash = "";
  }
  function owner(el: HTMLInputElement) {
    const pk = parsePubkey(el.value);
    ownerBad = !!el.value.trim() && !pk;
    if (!ownerBad) void router.set({ pubkey: pk });
  }
</script>

<div class="page">
  <div class="head">
    <h1>Media</h1>
    {#if mod}<button type="button" class="btn" onclick={() => (blocked = true)}>Blocked files</button>{/if}
  </div>
  {#if session.system && !session.system.blossomEnabled}
    <p class="note">The media server is turned off{#if session.can("admins.manage")}; turn it on under <a href={href("/storage")}>Storage</a>{/if}.</p>
  {/if}
  {#if stats.data}
    <div class="stack">
      <p class="num">{plural(stats.data.count, "file")}, {bytes(stats.data.bytes)}{#if stats.data.pending}, <button type="button" class="link" onclick={() => router.set({ status: "pending" })}>{num(stats.data.pending)} waiting for review</button>{/if}</p>
      {#if types.length}
        <div class="types" aria-hidden="true">{#each types as t, i (t.type)}<i style:flex-grow={t.bytes} style:opacity={1 - i * 0.18}></i>{/each}</div>
        <ul class="row wrap small dim legend">{#each types as t, i (t.type)}<li><i style:opacity={1 - i * 0.18}></i>{t.type} <span class="num">{bytes(t.bytes)}</span></li>{/each}</ul>
      {/if}
    </div>
  {:else if stats.error}<Failed error={stats.error} retry={stats.reload} />{/if}

  <div class="row wrap">
    {#if mod && list.items.length}<label class="check"><input type="checkbox" checked={picked.all} onchange={picked.toggleAll} />Select all</label>{/if}
    <div class="seg" role="group" aria-label="Status">
      {#each [["", "All"], ["pending", "Waiting"], ["approved", "Approved"], ["blocked", "Blocked"]] as [v, l]}<button type="button" aria-pressed={(q.status ?? "") === v} onclick={() => router.set({ status: v })}>{l}</button>{/each}
    </div>
    <select class="select auto" aria-label="File type" value={q.type ?? ""} onchange={(e) => router.set({ type: e.currentTarget.value })}>
      <option value="">Any type</option><option value="image/*">Images</option><option value="video/*">Video</option><option value="audio/*">Audio</option><option value="application/*">Documents</option><option value="text/*">Text</option>
    </select>
    <input class="input owner" type="search" aria-label="Uploaded by" placeholder="Uploaded by (npub or hex)" aria-invalid={ownerBad} value={q.pubkey ? shortNpub(q.pubkey) : ""} onfocus={(e) => q.pubkey && e.currentTarget.select()} onchange={(e) => owner(e.currentTarget)} />
  </div>
  <Pages {list} empty="No files" text={q.status || q.type || q.pubkey ? "Nothing matches these filters." : "Files people upload show up here."}>
    <MediaGrid items={list.items} picked={picked.has} onpick={mod ? picked.toggle : undefined} />
  </Pages>
  <SelectBar count={picked.size} clear={picked.clear} busy={act.busy}>
    <button type="button" class="btn sm" onclick={() => bulk("approve")}>Approve</button><button type="button" class="btn sm" onclick={() => bulk("block")}>Block</button><button type="button" class="btn sm danger" onclick={() => bulk("delete")}>Delete</button>
  </SelectBar>
</div>
{#if blocked}
  <Dialog title="Blocked files" text="These can’t be uploaded again." onclose={() => (blocked = false)} onsubmit={blockHash}>
    <div class="row"><input class="input grow mono" aria-label="SHA-256 hash to block" placeholder="SHA-256 hash of a file" autocapitalize="off" autocomplete="off" spellcheck="false" bind:value={hash} /><button class="btn sm" disabled={act.busy || !/^[0-9a-f]{64}$/i.test(hash.trim())}>Block</button></div>
    {#if blocklist.error}<Failed error={blocklist.error} retry={blocklist.reload} />
    {:else if !blocklist.data}<Loading rows={3} />
    {:else if !blocklist.data.length}<p class="dim">No files are blocked.</p>
    {:else}
      <ul class="list">
        {#each blocklist.data as b (b.sha256)}
          <li class="item row"><div class="grow"><code class="any small">{b.sha256}</code><p class="dim small" title={dateTime(b.createdAt)}>{b.reason || "No reason"}, {ago(b.createdAt)}{b.blockedBy ? ` by ${nameOf(b.blockedBy)}` : ""}</p></div>
            <button type="button" class="btn sm" disabled={act.busy} onclick={() => act.run(() => del(`/media/blocklist/${enc(b.sha256)}`), { done: "File unblocked", keys: ["media"] })}>Unblock</button></li>
        {/each}
      </ul>
    {/if}
  </Dialog>
{/if}

<style>
  .owner { width: 240px; }
  .types { display: flex; gap: 2px; height: 8px; max-width: 560px; border-radius: 4px; overflow: hidden; }
  i { background: var(--data); min-width: 2px; }
  .legend { gap: 4px 18px; }
  .legend li { display: flex; align-items: center; gap: 6px; }
  .legend i { width: 9px; height: 9px; border-radius: 2px; }
  @media (max-width: 760px) { .owner { width: 100%; } }
</style>
