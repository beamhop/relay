<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import Badges from "../components/Badges.svelte";
  import Chips from "../components/Chips.svelte";
  import Empty from "../components/Empty.svelte";
  import EventCard from "../components/EventCard.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import MediaGrid from "../components/MediaGrid.svelte";
  import Menu from "../components/Menu.svelte";
  import Pages from "../components/Pages.svelte";
  import UserLink from "../components/User.svelte";
  import { enc, get, items, patch } from "../lib/api";
  import { deleteEvents } from "../lib/events";
  import { ago, bytes, dateTime, num, plural } from "../lib/format";
  import { safeUrl } from "../lib/media";
  import { kindName, nameOf, npub as toNpub, parsePubkey } from "../lib/nostr";
  import { allow, ban, deny, remove, ROLES, setRole, simple } from "../lib/people";
  import { href, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Blob, NostrEvent, Paged, Role, UserDetail } from "../lib/types";
  import { Action, copy, leaveGuard, offsetPage, pages, query } from "../lib/ui.svelte";

  let { pubkey: raw }: { pubkey: string } = $props();
  const pubkey = $derived(parsePubkey(raw) ?? raw);
  const can = session.can;
  const act = new Action();
  const user = query(["user"], () => get<UserDetail>(`/users/${enc(pubkey)}`));
  const u = $derived(user.data);
  const guarded = $derived(u?.role === "owner");
  const npub = $derived(toNpub(pubkey));
  const tab = $derived(router.query.get("tab") === "media" && can("media.view") ? "media" : "events");

  // ------------------------------------------------------------- the form
  const UNLIMITED = Number.MAX_SAFE_INTEGER;
  const formOf = (u: UserDetail) => ({
    notes: u.notes, tags: u.tags, nip05Name: u.nip05Name ?? "",
    quota: u.blossomQuota === null ? "default" : u.blossomQuota >= UNLIMITED ? "unlimited" : "own",
    mb: u.blossomQuota === null || u.blossomQuota >= UNLIMITED ? "" : String(Math.round((u.blossomQuota / 1048576) * 100) / 100),
    events: u.rateLimit?.eventsPerMinute?.toString() ?? "", reqs: u.rateLimit?.reqPerMinute?.toString() ?? "",
  });
  type Form = ReturnType<typeof formOf>;
  let form = $state.raw<Form>();
  let base = $state.raw<Form>();
  $effect(() => {
    // what the relay sends replaces only the fields that weren't edited
    if (!u) return;
    const next = formOf(u);
    const [f, b] = [form, base];
    if (JSON.stringify(b) === JSON.stringify(next)) return;
    form = f && b ? (Object.fromEntries(Object.entries(next).map(([k, v]) => [k, same(f, b, k as keyof Form) ? v : f[k as keyof Form]])) as Form) : next;
    base = next;
  });
  const same = (a: Form, b: Form, k: keyof Form) => JSON.stringify(a[k]) === JSON.stringify(b[k]);
  const changed = $derived(form && base ? (Object.keys(form) as (keyof Form)[]).filter((k) => !same(form!, base!, k)) : []);
  const set = (p: Partial<Form>) => (form = { ...form!, ...p });
  const isNum = (s: string) => s.trim() === "" || Number(s) >= 0;
  const valid = $derived(!!form && isNum(form.events) && isNum(form.reqs) && (form.quota !== "own" || (form.mb.trim() !== "" && isNum(form.mb))));
  $effect(() => {
    router.guard = changed.length ? leaveGuard : null;
    return () => (router.guard = null);
  });
  async function save() {
    const f = form!;
    const has = (...k: (keyof Form)[]) => k.some((x) => changed.includes(x));
    const n = (s: string) => (s.trim() === "" ? undefined : Number(s));
    const body = {
      ...(has("notes") && { notes: f.notes }), ...(has("tags") && { tags: f.tags }), ...(has("nip05Name") && { nip05Name: f.nip05Name.trim() || null }),
      ...(has("quota", "mb") && { blossomQuota: f.quota === "default" ? null : f.quota === "unlimited" ? UNLIMITED : Math.round(Number(f.mb) * 1048576) }),
      ...(has("events", "reqs") && { rateLimit: n(f.events) === undefined && n(f.reqs) === undefined ? null : { eventsPerMinute: n(f.events), reqPerMinute: n(f.reqs) } }),
    };
    const r = await act.run(() => patch(`/users/${enc(pubkey)}`, body), { done: "User saved" });
    if (!r) return;
    [form, base] = [undefined, undefined];
    user.reload();
  }

  // ------------------------------------------------------------- activity
  const events = query(["events"], () => (can("content.view") ? items<NostrEvent>(`/users/${enc(pubkey)}/events`, { limit: 30 }) : undefined));
  const media = pages(["media"], (b: Blob) => b.sha256, (offset: number | undefined, signal) => (tab === "media" ? get<Paged<Blob>>("/media", { pubkey, limit: 24, offset: offset ?? 0 }, signal).then((r) => offsetPage(r, offset)) : Promise.resolve({ items: [] })));
  const all = $derived(href(`/content?f=${enc(JSON.stringify({ authors: [pubkey] }))}`));
</script>

<div class="page">
  <a class="back" href={href("/users")}><Icon name="back" size={16} />Users</a>
  {#if user.error && !u}
    <Failed error={user.error} retry={user.reload} />
  {:else if !u}
    <Loading />
  {:else}
    <header class="stack">
      <div class="row top who">
        <Avatar {pubkey} profile={u.profile} size={72} />
        <div class="grow stack tight">
          <div class="row wrap"><h1 class="any">{nameOf(pubkey, u.profile)}</h1><Badges {u} /></div>
          <button type="button" class="link mono small any" title="Copy npub" onclick={() => copy(npub, "npub copied")}>{npub}</button>
          {#if u.profile?.nip05}<span class="dim any">{u.profile.nip05}</span>{/if}
        </div>
        <div class="row wrap acts">
          {#if can("users.ban") && !guarded}
            {#if u.status !== "banned"}
              <button type="button" class="btn" disabled={act.busy} onclick={() => simple(act, u, u.status === "muted" ? "unmute" : "mute")}>{u.status === "muted" ? "Unmute" : "Mute"}</button>
              <button type="button" class="btn danger" disabled={act.busy} onclick={() => ban(act, u)}>Ban…</button>
            {:else}<button type="button" class="btn main" disabled={act.busy} onclick={() => simple(act, u, "unban")}>Lift ban</button>{/if}
          {/if}
          <Menu
            items={[
              { label: "Copy hex key", run: () => copy(pubkey, "Hex key copied") },
              { label: "View on njump.me", href: `https://njump.me/${npub}`, external: true },
              "line",
              can("content.delete") && { label: "Delete all events…", danger: true, run: () => void deleteEvents(act, { filters: [{ authors: [pubkey] }] }, `all events by ${nameOf(pubkey, u.profile)}`) },
              can("users.delete") && !guarded && (!u.role || can("admins.manage")) && { label: "Delete user…", danger: true, run: async () => { if (await remove(act, u)) void router.go("/users"); } },
            ]}
          />
        </div>
      </div>
      {#if u.status === "banned"}<p class="note bad">Banned{u.banReason ? `: ${u.banReason}` : ", no reason given"}</p>{/if}
      {#if u.status === "muted"}<p class="note warn">Muted: this person’s new events are dropped without telling them.</p>{/if}
      {#if u.profile?.about}<p class="about any">{u.profile.about}</p>{/if}
    </header>

    <dl class="stats">
      <div><dt>Stored events</dt><dd>{num(u.stats.eventCount)}</dd></div>
      <div><dt>Media</dt><dd>{num(u.stats.blobCount)}{#if u.stats.blobCount}<span class="dim small">{" "}{bytes(u.stats.blobBytes)}</span>{/if}</dd></div>
      <div><dt>Reported</dt><dd class={{ bad: u.stats.reportsAgainst > 0 }}>{plural(u.stats.reportsAgainst, "time")}</dd></div>
      <div><dt>Reports filed</dt><dd>{num(u.stats.reportsFiled)}</dd></div>
      <div><dt>First seen</dt><dd title={dateTime(u.firstSeenAt)}>{ago(u.firstSeenAt)}</dd></div>
      <div><dt>Last seen</dt><dd title={dateTime(u.lastSeenAt)}>{ago(u.lastSeenAt)}</dd></div>
      {#if u.invitedBy}<div><dt>Invited by</dt><dd><UserLink pubkey={u.invitedBy} size={20} /></dd></div>{/if}
      {#if safeUrl(u.profile?.website)}<div><dt>Website</dt><dd class="clip"><a href={safeUrl(u.profile?.website)} target="_blank" rel="noreferrer noopener">{u.profile?.website}</a></dd></div>{/if}
    </dl>

    <div class="split">
      <section class="stack act">
        <div class="tabs" role="tablist">
          <button role="tab" aria-selected={tab === "events"} onclick={() => router.set({ tab: undefined })}>Events</button>
          {#if can("media.view")}<button role="tab" aria-selected={tab === "media"} onclick={() => router.set({ tab: "media" })}>Media</button>{/if}
        </div>
        {#if tab === "events"}
          {#if u.stats.kinds.length}<div class="row wrap kinds">{#each u.stats.kinds.slice(0, 10) as k (k.kind)}<a class="tag" href={href(`/content?f=${enc(JSON.stringify({ authors: [pubkey], kinds: [k.kind] }))}`)}>{kindName(k.kind)} {num(k.count)}</a>{/each}</div>{/if}
          {#if events.error}
            <Failed error={events.error} retry={events.reload} />
          {:else if !events.data}
            <Loading rows={4} />
          {:else if !events.data.length}
            <Empty title="No stored events" />
          {:else}
            <div class="list">{#each events.data as e (e.id)}<EventCard event={e} compact ondelete={can("content.delete") ? () => void deleteEvents(act, { ids: [e.id] }) : undefined} />{/each}</div>
            {#if u.stats.eventCount > events.data.length}<div><a class="btn" href={all}>Show all events</a></div>{/if}
          {/if}
        {:else}
          <Pages list={media} empty="No uploads"><MediaGrid items={media.items} /></Pages>
        {/if}
      </section>

      <aside class="stack loose">
        <section class="stack">
          <h2>Access</h2>
          <label class="toggle"><span>On the allow-list<br /><span class="hint">Can publish when the relay is limited to an allow-list or invites.</span></span><input class="switch" type="checkbox" role="switch" checked={u.allowed} disabled={!can("users.edit") || act.busy} onchange={(e) => { const el = e.currentTarget; void allow(act, u, el.checked).then((r) => r || (el.checked = !el.checked)); }} /></label>
          <label class="toggle"><span>On the deny-list<br /><span class="hint">Always refused, whatever the access mode.</span></span><input class="switch" type="checkbox" role="switch" checked={u.denied} disabled={!can("users.edit") || act.busy} onchange={(e) => { const el = e.currentTarget; void deny(act, u, el.checked).then((r) => r || (el.checked = !el.checked)); }} /></label>
          {#if can("admins.manage")}
            <div class="field">
              <label for="role">Role in this panel</label>
              <select id="role" class="select" disabled={pubkey === session.me?.pubkey || act.busy} value={u.role ?? ""} onchange={async (e) => { const el = e.currentTarget; if (!(await setRole(act, u, (el.value || null) as Role | null))) el.value = u.role ?? ""; }}>
                <option value="">None</option>{#each ROLES as r}<option value={r.value}>{r.label}</option>{/each}
              </select>
              <p class="hint">{pubkey === session.me?.pubkey ? "You can’t change your own role." : (ROLES.find((r) => r.value === u.role)?.text ?? "Can’t sign in to this panel.")}</p>
            </div>
          {/if}
        </section>

        {#if form}
          <form class="stack" onsubmit={(e) => { e.preventDefault(); if (valid && changed.length) void save(); }}>
            <h2>Notes and limits</h2>
            <fieldset class="stack" disabled={!can("users.edit")}>
              <div class="field"><label for="notes">Notes</label><textarea id="notes" class="area" rows="3" placeholder="Only staff can read this" bind:value={() => form!.notes, (v) => set({ notes: v })}></textarea></div>
              <div class="field"><label for="tags">Tags</label><Chips id="tags" placeholder="Type and press Enter" disabled={!can("users.edit")} bind:value={() => form!.tags, (v) => set({ tags: v })} /></div>
              <div class="field"><label for="name">Name on this relay</label><input id="name" class="input" autocapitalize="off" spellcheck="false" placeholder="alice" bind:value={() => form!.nip05Name, (v) => set({ nip05Name: v })} /><p class="hint">Gives them name@domain (NIP-05).</p></div>
              <div class="field">
                <label for="quota">Media storage</label>
                <div class="row">
                  <select id="quota" class="select" bind:value={() => form!.quota, (v) => set({ quota: v })}><option value="default">Relay default</option><option value="own">Own limit</option><option value="unlimited">No limit</option></select>
                  {#if form.quota === "own"}<input class="input" inputmode="decimal" aria-label="Limit in MB" aria-invalid={!valid} bind:value={() => form!.mb, (v) => set({ mb: v })} /><span class="dim">MB</span>{/if}
                </div>
                {#if form.quota === "own" && Number(form.mb) === 0 && form.mb.trim()}<p class="hint">0 stops them from uploading.</p>{/if}
              </div>
              <div class="fields two">
                <div class="field"><label for="epm">Events per minute</label><input id="epm" class="input" inputmode="numeric" placeholder="Default" aria-invalid={!isNum(form.events)} bind:value={() => form!.events, (v) => set({ events: v })} /></div>
                <div class="field"><label for="rpm">Requests per minute</label><input id="rpm" class="input" inputmode="numeric" placeholder="Default" aria-invalid={!isNum(form.reqs)} bind:value={() => form!.reqs, (v) => set({ reqs: v })} /></div>
              </div>
            </fieldset>
            {#if changed.length}
              <div class="row"><button class="btn main" disabled={!valid || act.busy}>Save changes</button><button type="button" class="btn plain" onclick={() => (form = base)}>Discard</button></div>
            {/if}
          </form>
        {/if}
      </aside>
    </div>
  {/if}
</div>

<style>
  .back { display: inline-flex; gap: 5px; align-items: center; justify-self: start; text-decoration: none; margin-bottom: -10px; }
  .acts { gap: 6px; }
  .about { max-width: 72ch; white-space: pre-wrap; }
  .stats { display: grid; grid-template-columns: repeat(auto-fill, minmax(130px, 1fr)); gap: 14px 20px; }
  .stats dt { color: var(--dim); font-size: 13px; }
  .stats dd { font-size: 16px; }
  .split { display: grid; grid-template-columns: minmax(0, 1fr) 320px; gap: 44px; align-items: start; }
  .kinds { gap: 5px; }
  .kinds a { text-decoration: none; }
  .two { grid-template-columns: 1fr 1fr; align-items: end; }
  @media (max-width: 1000px) { .split { grid-template-columns: 1fr; } .split aside { order: -1; } }
  @media (max-width: 760px) { .who { flex-wrap: wrap; } .who > .grow { flex-basis: calc(100% - 90px); } }
</style>
