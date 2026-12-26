<script lang="ts">
  import { del, enc, mediaUrl, post } from "../lib/api";
  import { ago, bytes, dateTime } from "../lib/format";
  import { shortHex } from "../lib/nostr";
  import { session } from "../lib/session.svelte";
  import type { Blob, BlobStatus } from "../lib/types";
  import { Action, ask, copy } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import Swipe from "./Swipe.svelte";
  import User from "./User.svelte";

  let { items, picked, onpick }: { items: Blob[]; picked?: (id: string) => boolean; onpick?: (id: string) => void } = $props();
  let open = $state<string | null>(null);
  const at = $derived(items.findIndex((b) => b.sha256 === open));
  const b = $derived(items[at]);
  const act = new Action();
  const mod = $derived(session.can("media.moderate"));
  const top = (b: Blob) => b.type.split("/")[0];
  const STATUS = { approved: ["ok", "Approved"], pending: ["warn", "Waiting for review"], blocked: ["bad", "Blocked"] } as const;

  const status = (b: Blob, s: BlobStatus) => act.run(() => post(`/media/${enc(b.sha256)}/status`, { status: s }), { done: s === "approved" ? "File approved" : "File blocked", keys: ["media"] });
  async function remove(b: Blob) {
    const a = await ask({ title: "Delete this file?", text: `${bytes(b.size)}, ${b.type}. This can’t be undone.`, confirm: "Delete", danger: true, options: [{ key: "block", label: "Also refuse this file if someone uploads it again", on: true }] });
    if (!a) return;
    const next = items[at + 1]?.sha256 ?? items[at - 1]?.sha256 ?? null;
    if (await act.run(() => del(`/media/${enc(b.sha256)}${a.options.block ? "?block=true" : ""}`), { done: "File deleted", keys: ["media"] })) if (open === b.sha256) open = next;
  }
  const step = (d: number) => items[at + d] && (open = items[at + d].sha256);
  let x0 = 0;
</script>

<svelte:window onkeydown={(e) => { if (!b || (e.target as Element).closest?.("input, video, audio, [role=menu]")) return; if (e.key === "ArrowRight") step(1); if (e.key === "ArrowLeft") step(-1); }} />

<ul class="media">
  {#each items as m (m.sha256)}
    <li class={{ on: picked?.(m.sha256) }}>
      <Swipe left={mod && { label: "Delete", tone: "bad", run: () => void remove(m) }} right={mod && m.status !== "approved" && { label: "Approve", tone: "ok", run: () => void status(m, "approved") }}>
        <button type="button" class="tile" onclick={() => (open = m.sha256)} aria-label="Open {m.type}, {bytes(m.size)}, {STATUS[m.status][1]}">
          {#if m.hasThumbnail || top(m) === "image"}<img src={mediaUrl(m.sha256, m.hasThumbnail)} alt="" loading="lazy" class={{ off: m.status === "blocked" }} />{:else}<span class="type dim"><Icon name={top(m) === "video" ? "video" : top(m) === "audio" ? "audio" : "file"} size={28} />{m.type}</span>{/if}
          {#if m.status !== "approved"}<span class="tag {STATUS[m.status][0]} state">{m.status === "pending" ? "Waiting" : "Blocked"}</span>{/if}
        </button>
      </Swipe>
      <div class="cap small">
        {#if onpick}<input type="checkbox" checked={picked?.(m.sha256)} onchange={() => onpick(m.sha256)} aria-label="Select this file" />{/if}
        <span class="dim num">{bytes(m.size)}</span>
      </div>
    </li>
  {/each}
</ul>

{#if b}
  <Dialog wide title={b.type} text="{at + 1} of {items.length}" onclose={() => (open = null)}>
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="view" ontouchstart={(e) => (x0 = e.touches[0].clientX)} ontouchend={(e) => { const d = e.changedTouches[0].clientX - x0; if (Math.abs(d) > 60) step(d < 0 ? 1 : -1); }}>
      {#key b.sha256}
        {#if top(b) === "image"}<img src={mediaUrl(b.sha256)} alt="Uploaded file" />
        {:else if top(b) === "video"}<!-- svelte-ignore a11y_media_has_caption --><video src={mediaUrl(b.sha256)} controls playsinline></video>
        {:else if top(b) === "audio"}<audio src={mediaUrl(b.sha256)} controls></audio>
        {:else}<Icon name="file" size={40} />{/if}
      {/key}
    </div>
    <div class="row"><button type="button" class="btn sm" disabled={at <= 0} onclick={() => step(-1)}><Icon name="back" />Previous</button><button type="button" class="btn sm" disabled={at >= items.length - 1} onclick={() => step(1)}>Next<Icon name="next" /></button></div>
    <dl class="facts">
      <dt>Status</dt><dd><span class="tag {STATUS[b.status][0]}">{STATUS[b.status][1]}</span></dd>
      <dt>Uploaded</dt><dd title={dateTime(b.createdAt)}>{ago(b.createdAt)}, {bytes(b.size)}</dd>
      <dt>By</dt><dd class="stack">{#each b.owners.slice(0, 5) as o (o)}<div><User pubkey={o} size={22} /></div>{:else}Unknown{/each}{#if b.owners.length > 5}<span class="dim">and {b.owners.length - 5} more</span>{/if}</dd>
      <dt>SHA-256</dt><dd><button type="button" class="link mono" onclick={() => copy(b.sha256, "Hash copied")}>{shortHex(b.sha256, 10)}</button></dd>
    </dl>
    {#snippet actions()}
      <a class="btn" href={mediaUrl(b.sha256)} target="_blank" rel="noreferrer">Open file</a>
      {#if mod}
        {#if b.status !== "blocked"}<button type="button" class="btn" disabled={act.busy} onclick={() => status(b, "blocked")}>Block</button>{/if}
        <button type="button" class="btn danger" disabled={act.busy} onclick={() => remove(b)}>Delete…</button>
        {#if b.status !== "approved"}<button type="button" class="btn main" disabled={act.busy} onclick={() => status(b, "approved")}>Approve</button>{/if}
      {/if}
    {/snippet}
  </Dialog>
{/if}

<style>
  .media { display: grid; grid-template-columns: repeat(auto-fill, minmax(150px, 1fr)); gap: 14px; }
  li { border-radius: 8px; }
  li.on { box-shadow: 0 0 0 3px var(--sheet), 0 0 0 5px var(--beam); }
  .state { position: absolute; top: 6px; left: 6px; }
  .tile { position: relative; display: grid; place-items: center; width: 100%; aspect-ratio: 1; padding: 0; border: 0; border-radius: 8px; overflow: hidden; background: var(--well); }
  .tile img { width: 100%; height: 100%; object-fit: cover; }
  .tile:hover img { opacity: .9; }
  .off { filter: grayscale(1); opacity: .45; }
  .type { display: grid; justify-items: center; gap: 6px; padding: 8px; overflow-wrap: anywhere; }
  .cap { display: flex; align-items: center; gap: 7px; padding: 5px 2px; min-height: 30px; }
  .view { display: grid; place-items: center; min-height: 160px; border-radius: 8px; background: var(--well); overflow: hidden; }
  .view img, .view video { max-height: 52dvh; }
  .view audio { width: 90%; }
  @media (max-width: 760px) { .media { grid-template-columns: repeat(auto-fill, minmax(104px, 1fr)); gap: 10px; } }
</style>
