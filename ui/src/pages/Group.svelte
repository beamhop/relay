<script lang="ts">
  import Avatar from "../components/Avatar.svelte";
  import Failed from "../components/Failed.svelte";
  import GroupTags from "../components/GroupTags.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import User from "../components/User.svelte";
  import { del, enc, get } from "../lib/api";
  import { date, num } from "../lib/format";
  import { groupKey } from "../lib/groups";
  import { npub } from "../lib/nostr";
  import { href, router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Group } from "../lib/types";
  import { Action, ask, copy, query } from "../lib/ui.svelte";

  let { id }: { id: string } = $props();
  const group = query(["groups"], () => get<Group>(`/groups/${enc(id)}`));
  const act = new Action();
  let find = $state("");
  const members = $derived((group.data?.memberList ?? group.data?.admins.map((pubkey) => ({ pubkey, roles: ["admin"] })) ?? []).toSorted((a, b) => b.roles.length - a.roles.length));
  const seen = $derived(members.filter((m) => !find || m.pubkey.includes(find.toLowerCase()) || npub(m.pubkey).includes(find.toLowerCase()) || m.roles.join(" ").includes(find.toLowerCase())));
  async function remove() {
    const name = group.data?.name || id;
    if (!(await ask({ title: `Delete “${name}”?`, text: "Deletes the group with its members and all its messages from this relay. This can’t be undone.", confirm: "Delete group", danger: true }))) return;
    if (await act.run(() => del(`/groups/${enc(id)}`), { done: "Group deleted" })) void router.go("/groups");
  }
</script>

<div class="page">
  <a class="back" href={href("/groups")}><Icon name="back" size={16} />Groups</a>
  {#if group.error && !group.data}<Failed error={group.error} retry={group.reload} />
  {:else if !group.data}<Loading />
  {:else}
    {const g = $derived(group.data)}
    <header class="row top">
      <Avatar pubkey={groupKey(g.id)} picture={g.picture} size={64} />
      <div class="grow stack tight">
        <div class="row wrap"><h1 class="any">{g.name || g.id}</h1><GroupTags {g} /></div>
        <button type="button" class="link mono small" title="Copy the group’s id" onclick={() => copy(g.id, "Group id copied")}>{g.id}</button>
        {#if g.about}<p class="about any">{g.about}</p>{/if}
        <p class="dim">{num(g.members)} members, created {date(g.createdAt)}</p>
      </div>
      <div class="row">
        {#if session.can("content.view")}<a class="btn" href={href(`/content?f=${enc(JSON.stringify({ "#h": [g.id] }))}`)}>Show messages</a>{/if}
        {#if session.can("groups.manage")}<button type="button" class="btn danger" disabled={act.busy} onclick={remove}>Delete…</button>{/if}
      </div>
    </header>
    <section class="stack">
      <div class="head"><h2>Members</h2>{#if members.length > 12}<input class="input search" type="search" aria-label="Search members" placeholder="npub, hex or role" bind:value={find} />{/if}</div>
      <ul class="people">
        {#each seen.slice(0, 300) as m (m.pubkey)}<li class="row"><User pubkey={m.pubkey} size={28} />{#each m.roles as r}<span class="tag sea">{r}</span>{/each}</li>{:else}<li class="dim">Nobody found.</li>{/each}
      </ul>
      {#if seen.length > 300}<p class="dim">Showing 300 of {num(seen.length)}. Search to find someone.</p>{/if}
    </section>
  {/if}
</div>

<style>
  .back { display: inline-flex; gap: 5px; align-items: center; justify-self: start; text-decoration: none; margin-bottom: -10px; }
  .about { max-width: 72ch; }
  .search { width: 240px; }
  @media (max-width: 760px) { header { flex-wrap: wrap; } header > .grow { flex-basis: calc(100% - 80px); } }
  .people { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(260px, 100%), 1fr)); gap: 12px 24px; }
</style>
