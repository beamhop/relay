<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Empty from "../components/Empty.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import Qr from "../components/Qr.svelte";
  import Swipe from "../components/Swipe.svelte";
  import User from "../components/User.svelte";
  import { del, enc, items, post } from "../lib/api";
  import { ago, date, num, now, plural } from "../lib/format";
  import type { Invite } from "../lib/types";
  import { Action, ask, copy, query } from "../lib/ui.svelte";

  const invites = query(["invites"], () => items<Invite>("/invites"));
  const list = $derived((invites.data ?? []).toSorted((a, b) => b.createdAt - a.createdAt));
  const act = new Action();
  const ended = (i: Invite) => (i.expiresAt && i.expiresAt < now() ? "Expired" : i.maxUses && i.uses >= i.maxUses ? "Used up" : "");
  let shown = $state.raw<Invite | null>(null);
  let creating = $state(false);
  let made = $state.raw<Invite[] | null>(null);
  let form = $state({ count: 1, maxUses: 1, days: undefined as number | undefined, note: "" });
  const whole = (n: unknown, lo: number, hi = 1e9) => Number.isInteger(n) && (n as number) >= lo && (n as number) <= hi;
  const valid = $derived(whole(form.count, 1, 500) && whole(form.maxUses, 0) && (form.days == null || whole(form.days, 1, 36500)));

  async function create() {
    if (!valid) return;
    const r = await act.run(() => post<{ items: Invite[] }>("/invites", { count: form.count, maxUses: form.maxUses, expiresAt: form.days ? now() + form.days * 86_400 : null, note: form.note.trim() || undefined }), { keys: ["invites"] });
    if (!r) return;
    creating = false;
    form = { count: 1, maxUses: 1, days: undefined, note: "" };
    if (r.value.items.length === 1) shown = r.value.items[0];
    else made = r.value.items;
  }
  async function revoke(i: Invite) {
    if (await ask({ title: "Revoke this invite?", text: "Its link stops working. People who already joined keep their access.", confirm: "Revoke", danger: true }))
      if (await act.run(() => del(`/invites/${enc(i.code)}`), { done: "Invite revoked", keys: ["invites"] })) shown = null;
  }
</script>

<div class="page">
  <div class="head"><h1>Invites</h1><button type="button" class="btn main" onclick={() => (creating = true)}><Icon name="plus" />Create invite</button></div>
  {#if invites.error && !invites.data}<Failed error={invites.error} retry={invites.reload} />
  {:else if !invites.data}<Loading />
  {:else if !list.length}<Empty title="No invites" text="Whoever opens an invite link is put on the allow-list, so they can publish when the relay is invite only." />
  {:else}
    <ul class="list">
      {#each list as i (i.code)}
        <li>
          <Swipe left={{ label: "Revoke", tone: "bad", run: () => void revoke(i) }}>
            <div class={["item inv", { done: ended(i) }]}>
              <div class="code"><button type="button" class="link mono" onclick={() => (shown = i)}>{i.code}</button>{#if ended(i)} <span class="tag">{ended(i)}</span>{/if}{#if i.note}<p class="any">{i.note}</p>{/if}</div>
              <span class="num">{i.maxUses ? `${num(i.uses)} of ${num(i.maxUses)} used` : `${num(i.uses)} used, no limit`}</span>
              <span class="dim">{i.expiresAt ? `${i.expiresAt < now() ? "Expired" : "Until"} ${date(i.expiresAt)}` : "Never expires"}</span>
              <span class="dim small by"><User pubkey={i.createdBy} size={20} /> {ago(i.createdAt)}</span>
              <span class="row acts"><button type="button" class="btn plain icon sm" aria-label="Copy link" title="Copy link" onclick={() => copy(i.url, "Link copied")}><Icon name="copy" /></button><button type="button" class="btn plain icon sm" aria-label="Show QR code" title="Show QR code" onclick={() => (shown = i)}><Icon name="qr" /></button><button type="button" class="btn plain icon sm" aria-label="Revoke" title="Revoke" onclick={() => revoke(i)}><Icon name="trash" /></button></span>
            </div>
          </Swipe>
        </li>
      {/each}
    </ul>
  {/if}
</div>

{#if creating}
  <Dialog title="Create invite" onclose={() => (creating = false)} onsubmit={create}>
    <div class="fields two">
      <div class="field"><label for="uses">People per invite</label><input id="uses" class="input" type="number" min="0" data-focus bind:value={form.maxUses} aria-invalid={!whole(form.maxUses, 0)} /><p class="hint">0 means no limit.</p></div>
      <div class="field"><label for="days">Expires after</label><input id="days" class="input" type="number" min="1" placeholder="Never" bind:value={form.days} /><p class="hint">Days, or empty.</p></div>
    </div>
    <div class="field"><label for="note">Note (optional)</label><input id="note" class="input" placeholder="Book club" bind:value={form.note} /></div>
    <div class="field"><label for="count">How many invites</label><input id="count" class="input" type="number" min="1" max="500" bind:value={form.count} aria-invalid={!whole(form.count, 1, 500)} /></div>
    {#snippet actions()}<button class="btn main" disabled={!valid || act.busy}>{form.count > 1 ? `Create ${form.count} invites` : "Create invite"}</button>{/snippet}
  </Dialog>
{/if}
{#if shown}
  {const i = $derived(shown)}
  <Dialog title="Invite {i.code}" text={i.note || undefined} onclose={() => (shown = null)}>
    <Qr text={i.url} label="QR code of the invite link" />
    <p class="mono any">{i.url}</p>
    {#snippet actions()}<button type="button" class="btn danger" onclick={() => revoke(i)}>Revoke…</button><button type="button" class="btn main" data-focus onclick={() => copy(i.url, "Link copied")}>Copy link</button>{/snippet}
  </Dialog>
{/if}
{#if made}
  {const all = $derived(made)}
  <Dialog title="{plural(all.length, 'invite')} created" onclose={() => (made = null)}>
    <ul class="list">{#each all as i (i.code)}<li class="item row"><span class="mono small any grow">{i.url}</span><button type="button" class="btn plain icon sm" aria-label="Copy link" onclick={() => copy(i.url, "Link copied")}><Icon name="copy" /></button></li>{/each}</ul>
    {#snippet actions()}<button type="button" class="btn main" onclick={() => copy(all.map((i) => i.url).join("\n"), "Links copied")}>Copy all links</button>{/snippet}
  </Dialog>
{/if}

<style>
  .inv { display: grid; grid-template-columns: minmax(0, 1.4fr) 150px 160px minmax(0, 1fr) auto; gap: 4px 18px; align-items: center; }
  .done > :not(.acts) { opacity: .65; }
  .acts { gap: 2px; }
  .two { grid-template-columns: 1fr 1fr; }
  @media (max-width: 900px) { .inv { grid-template-columns: minmax(0, 1fr) auto; } .inv > :nth-child(n + 2):not(.acts) { grid-column: 1; font-size: 13px; } .acts { grid-column: 2; grid-row: 1; } }
</style>
