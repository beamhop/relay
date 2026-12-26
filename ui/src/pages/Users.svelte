<script lang="ts">
  import Badges from "../components/Badges.svelte";
  import Dialog from "../components/Dialog.svelte";
  import Icon from "../components/Icon.svelte";
  import Menu from "../components/Menu.svelte";
  import Pages from "../components/Pages.svelte";
  import SelectBar from "../components/SelectBar.svelte";
  import Swipe from "../components/Swipe.svelte";
  import UserLink from "../components/User.svelte";
  import { get, post } from "../lib/api";
  import { ago, dateTime, num, plural } from "../lib/format";
  import { parsePubkey } from "../lib/nostr";
  import { allow, ban, remove, ROLES, simple } from "../lib/people";
  import { href, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { BulkResult, BulkUserAction, Paged, User } from "../lib/types";
  import { Action, ask, offsetPage, pages, selection, toast } from "../lib/ui.svelte";

  const q = $derived(Object.fromEntries(["search", "status", "role", "allowed", "tag", "sort"].map((k) => [k, router.query.get(k) ?? undefined])));
  const list = pages(["users"], (u: User) => u.pubkey, (offset: number | undefined, signal) => get<Paged<User>>("/users", { ...q, limit: 50, offset: offset ?? 0 }, signal).then((r) => offsetPage(r, offset)));
  const picked = selection(() => list.items.map((u) => u.pubkey));
  const chosen = $derived(list.items.filter((u) => picked.has(u.pubkey)));
  const act = new Action();
  const can = session.can;

  let find = $state(router.query.get("search") ?? "");
  let timer: ReturnType<typeof setTimeout>;
  $effect(() => {
    // a link elsewhere (the palette) changed the search
    const s = router.query.get("search") ?? "";
    find = s;
  });
  const type = () => {
    clearTimeout(timer);
    timer = setTimeout(() => router.set({ search: find.trim() || undefined }), 300);
  };
  const filters = $derived(["status", "role", "allowed", "tag"].filter((k) => q[k]).length);
  let showFilters = $state(false);

  const DONE: Partial<Record<BulkUserAction, string>> = {
    ban: "banned", unban: "unbanned", mute: "muted", unmute: "unmuted", allow: "added to the allow-list", disallow: "removed from the allow-list", deny: "added to the deny-list",
    undeny: "removed from the deny-list", "delete-events": "cleared of events", delete: "deleted", "add-tag": "tagged", "remove-tag": "untagged",
  };
  async function bulk(action: BulkUserAction, pubkeys = picked.ids) {
    const n = plural(pubkeys.length, "user");
    let body: { reason?: string; tag?: string } = {};
    if (action === "add-tag" || action === "remove-tag") {
      const a = await ask({ title: action === "add-tag" ? `Tag ${n}` : `Remove a tag from ${n}`, confirm: action === "add-tag" ? "Add tag" : "Remove tag", input: { label: "Tag", required: true } });
      if (!a) return;
      body = { tag: a.input };
    } else if (["ban", "deny", "delete", "delete-events"].includes(action)) {
      const a = await ask({
        title: { ban: `Ban ${n}?`, deny: `Put ${n} on the deny-list?`, delete: `Delete ${n}?`, "delete-events": `Delete all events of ${n}?` }[action as string]!,
        text: action === "delete" ? "Removes them with all their events and media. This can’t be undone." : action === "delete-events" ? "This can’t be undone." : "They can’t publish any more.",
        confirm: action === "ban" ? "Ban" : action === "deny" ? "Deny" : "Delete", danger: true, input: action === "ban" ? { label: "Reason (optional)" } : undefined,
      });
      if (!a) return;
      body = { reason: a.input || undefined };
    }
    const r = await act.run(() => post<BulkResult>("/users/bulk", { pubkeys, action, ...body }), { keys: ["users", "events", "media", "reports"] });
    if (!r) return;
    const { ok, failed, remaining } = r.value;
    toast(failed.length || remaining?.length ? "warn" : "ok", `${plural(ok, "user")} ${DONE[action]}`, {
      text: failed.length ? `${failed.length} failed: ${failed[0].error}` : remaining?.length ? `${remaining.length} are left: the relay ran out of time.` : undefined,
      action: remaining?.length ? { label: "Continue with the rest", run: () => void bulk(action, remaining) } : undefined,
    });
    picked.clear();
  }

  let adding = $state(false);
  let who = $state("");
  let allowed = $state(true);
  let notes = $state("");
  const pubkey = $derived(parsePubkey(who));
  async function add() {
    if (!pubkey) return;
    if (!(await act.run(() => post("/users", { pubkey, allowed, notes: notes.trim() || undefined }), { done: "User added", keys: ["users"] }))) return;
    [adding, who, notes] = [false, "", ""];
  }
</script>

<div class="page">
  <div class="head">
    <h1>Users{#if list.total !== undefined}<span class="dim num total">{num(list.total)}</span>{/if}</h1>
    {#if can("users.edit")}<button type="button" class="btn main" onclick={() => (adding = true)}><Icon name="plus" />Add user</button>{/if}
  </div>
  <div class="stack">
    <div class="row">
      <input class="input" type="search" aria-label="Search users" placeholder="Name, npub, hex, tag or note" autocapitalize="off" bind:value={find} oninput={type} />
      <button type="button" class="btn phone" aria-expanded={showFilters} onclick={() => (showFilters = !showFilters)}><Icon name="filter" />{filters || ""}<span class="sr">Filters</span></button>
    </div>
    <div class={["filters", { open: showFilters }]}>
      <select class="select auto" aria-label="Status" value={q.status ?? ""} onchange={(e) => router.set({ status: e.currentTarget.value })}><option value="">Any status</option><option value="active">Active</option><option value="muted">Muted</option><option value="banned">Banned</option></select>
      <select class="select auto" aria-label="Role" value={q.role ?? ""} onchange={(e) => router.set({ role: e.currentTarget.value })}><option value="">Any role</option>{#each ROLES as r}<option value={r.value}>{r.label}</option>{/each}</select>
      <select class="select auto" aria-label="Allow-list" value={q.allowed ?? ""} onchange={(e) => router.set({ allowed: e.currentTarget.value })}><option value="">Allowed or not</option><option value="true">On the allow-list</option><option value="false">Not on the allow-list</option></select>
      <input class="input tagf" aria-label="Tag" placeholder="Tag" value={q.tag ?? ""} onchange={(e) => router.set({ tag: e.currentTarget.value.trim() })} />
      <select class="select auto" aria-label="Sort by" value={q.sort ?? ""} onchange={(e) => router.set({ sort: e.currentTarget.value })}><option value="">Last seen first</option><option value="firstSeen">Newest first</option><option value="eventCount">Most events first</option></select>
      {#if filters}<button type="button" class="link" onclick={() => router.set({ status: "", role: "", allowed: "", tag: "" })}>Clear filters</button>{/if}
    </div>
  </div>

  <Pages {list} empty="No users found" text={q.search || filters ? "Try another search or clear the filters." : "People appear here once they publish, or when you add them."}>
    <div class="grid headrow small dim">
      {#if can("users.edit")}<input type="checkbox" checked={picked.all} onchange={picked.toggleAll} aria-label="Select all loaded users" />{:else}<span></span>{/if}
      <span>User</span><span>Tags</span><span class="r">Events</span><span class="r">Last seen</span><span></span>
    </div>
    <ul class="list">
      {#each list.items as u (u.pubkey)}
        {const guarded = $derived(u.role === "owner")}
        <li>
          <Swipe
            left={can("users.ban") && !guarded && u.status !== "banned" && { label: "Ban", tone: "bad", run: () => void ban(act, u) }}
            right={u.status === "banned" ? can("users.ban") && { label: "Lift ban", tone: "ok", run: () => void simple(act, u, "unban") } : can("users.edit") && !u.allowed && { label: "Allow", tone: "ok", run: () => void allow(act, u, true) }}
          >
            <div class={["grid item", { on: picked.has(u.pubkey), pick: picked.has(u.pubkey) }]}>
              {#if can("users.edit")}<input type="checkbox" checked={picked.has(u.pubkey)} onchange={() => picked.toggle(u.pubkey)} aria-label="Select this user" />{:else}<span></span>{/if}
              <div class="who row"><UserLink pubkey={u.pubkey} profile={u.profile} size={34} /><Badges {u} /></div>
              <div class="tags row wrap">{#each u.tags as t (t)}<button type="button" class="tag" title="Show users with this tag" onclick={() => router.set({ tag: t })}>{t}</button>{/each}</div>
              <span class="num r ev">{num(u.eventCount)}<span class="phone-in">{" "}events</span></span>
              <span class="r dim nowrap seen" title={dateTime(u.lastSeenAt)}>{ago(u.lastSeenAt)}</span>
              <Menu
                sm label="Actions for this user"
                items={[
                  { label: "Open", href: href(`/users/${u.pubkey}`) },
                  can("content.view") && { label: "Show events", href: href(`/content?f=${encodeURIComponent(JSON.stringify({ authors: [u.pubkey] }))}`) },
                  "line",
                  can("users.edit") && { label: u.allowed ? "Remove from allow-list" : "Add to allow-list", run: () => void allow(act, u, !u.allowed) },
                  can("users.ban") && !guarded && u.status !== "banned" && { label: u.status === "muted" ? "Unmute" : "Mute", run: () => void simple(act, u, u.status === "muted" ? "unmute" : "mute") },
                  can("users.ban") && !guarded && (u.status === "banned" ? { label: "Lift ban", run: () => void simple(act, u, "unban") } : { label: "Ban…", danger: true, run: () => void ban(act, u) }),
                  can("users.delete") && !guarded && (!u.role || can("admins.manage")) && { label: "Delete…", danger: true, run: () => void remove(act, u) },
                ]}
              />
            </div>
          </Swipe>
        </li>
      {/each}
    </ul>
  </Pages>
  <SelectBar count={picked.size} clear={picked.clear} busy={act.busy}>
    {#if can("users.ban")}
      {#if chosen.some((u) => u.status !== "banned")}<button type="button" class="btn sm danger" onclick={() => bulk("ban")}>Ban</button>{/if}
      {#if chosen.some((u) => u.status === "banned")}<button type="button" class="btn sm" onclick={() => bulk("unban")}>Lift ban</button>{/if}
      {#if chosen.some((u) => u.status === "active")}<button type="button" class="btn sm" onclick={() => bulk("mute")}>Mute</button>{/if}
    {/if}
    <Menu
      sm text="More"
      items={[
        { label: "Add to allow-list", run: () => void bulk("allow") }, { label: "Remove from allow-list", run: () => void bulk("disallow") },
        { label: "Add to deny-list…", run: () => void bulk("deny") }, { label: "Remove from deny-list", run: () => void bulk("undeny") },
        can("users.ban") && chosen.some((u) => u.status === "muted") && { label: "Unmute", run: () => void bulk("unmute") },
        "line", { label: "Add a tag…", run: () => void bulk("add-tag") }, { label: "Remove a tag…", run: () => void bulk("remove-tag") },
        "line", can("content.delete") && { label: "Delete their events…", danger: true, run: () => void bulk("delete-events") },
        can("users.delete") && { label: "Delete users…", danger: true, run: () => void bulk("delete") },
      ]}
    />
  </SelectBar>
</div>
{#if adding}
  <Dialog title="Add a user" text="For someone the relay hasn’t seen yet." onclose={() => (adding = false)} onsubmit={add}>
    <div class="field">
      <label for="pk">npub or hex key</label>
      <input id="pk" class="input" data-focus autocapitalize="off" autocomplete="off" placeholder="npub1…" aria-invalid={!!who.trim() && !pubkey} bind:value={who} />
      {#if who.trim() && !pubkey}<p class="hint bad">This isn’t a valid npub or hex key.</p>{/if}
    </div>
    <label class="check"><input type="checkbox" bind:checked={allowed} />Put them on the allow-list</label>
    <div class="field"><label for="notes">Notes (optional)</label><textarea id="notes" class="area" rows="2" bind:value={notes}></textarea></div>
    {#snippet actions()}<button class="btn main" disabled={!pubkey || act.busy}>Add user</button>{/snippet}
  </Dialog>
{/if}

<style>
  .total { margin-inline-start: 10px; font-weight: 400; font-size: 16px; }
  .filters { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .tagf { width: 130px; }
  .phone, .phone-in { display: none; }
  .grid { display: grid; grid-template-columns: 18px minmax(0, 1fr) minmax(0, 200px) 70px 100px 30px; gap: 4px 14px; align-items: center; }
  .headrow { padding: 0 0 6px; }
  .r { text-align: end; }
  .tags { gap: 4px; }
  @media (max-width: 760px) {
    .phone { display: inline-flex; }
    .phone-in { display: inline; }
    .filters:not(.open) { display: none; }
    .filters > * { flex: 1 1 45%; }
    .headrow { grid-template-columns: 18px 1fr; } .headrow > :nth-child(n + 3) { display: none; }
    .item { grid-template-columns: 18px minmax(0, 1fr) auto auto; }
    .who { grid-column: 2 / 4; flex-wrap: wrap; }
    .item > :global(.btn) { grid-column: 4; grid-row: 1; }
    .item > .tags { grid-column: 2 / -1; grid-row: 3; }
    .item > .ev { grid-column: 2; grid-row: 2; text-align: start; font-size: 13px; color: var(--dim); }
    .item > .seen { grid-column: 3 / -1; grid-row: 2; font-size: 13px; }
    .tags:empty { display: none; }
  }
</style>
