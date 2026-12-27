<script lang="ts">
  import Empty from "../components/Empty.svelte";
  import Failed from "../components/Failed.svelte";
  import GroupDialog from "../components/GroupDialog.svelte";
  import GroupTags from "../components/GroupTags.svelte";
  import Avatar from "../components/Avatar.svelte";
  import Loading from "../components/Loading.svelte";
  import { enc, items } from "../lib/api";
  import { date, num } from "../lib/format";
  import { groupKey } from "../lib/groups";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Group } from "../lib/types";
  import { query } from "../lib/ui.svelte";

  const groups = query(["groups"], () => items<Group>("/groups"));
  let find = $state("");
  let creating = $state(false);
  const list = $derived((groups.data ?? []).filter((g) => `${g.name} ${g.id} ${g.about}`.toLowerCase().includes(find.toLowerCase())).sort((a, b) => b.members - a.members));
</script>

<div class="page">
  <div class="head"><h1>Groups</h1>{#if session.can("groups.manage")}<button type="button" class="btn" onclick={() => (creating = true)}>New group</button>{/if}</div>
  {#if groups.error && !groups.data}<Failed error={groups.error} retry={groups.reload} />
  {:else if !groups.data}<Loading />
  {:else if !groups.data.length}<Empty title="No groups" text="Groups people create with a NIP-29 client show up here." />
  {:else}
    <input class="input search" type="search" aria-label="Search groups" placeholder="Name, id or description" bind:value={find} />
    <ul class="list">
      {#each list as g (g.id)}
        <li>
          <a class="item" href={href(`/groups/${enc(g.id)}`)}>
            <Avatar pubkey={groupKey(g.id)} picture={g.picture} size={36} />
            <span class="main"><span class="row wrap"><span class="strong any">{g.name || g.id}</span><GroupTags {g} /></span>{#if g.about}<span class="dim clip block">{g.about}</span>{/if}</span>
            <span class="num r">{num(g.members)}<span class="dim small">{" "}members</span></span>
            <span class="dim small r when">since {date(g.createdAt)}</span>
          </a>
        </li>
      {:else}<li><p class="item dim">No group matches “{find}”.</p></li>{/each}
    </ul>
  {/if}
</div>
{#if creating}<GroupDialog onclose={() => (creating = false)} />{/if}

<style>
  .search { max-width: 340px; }
  a.item { display: grid; grid-template-columns: 36px minmax(0, 1fr) 110px 130px; gap: 4px 14px; align-items: center; color: inherit; text-decoration: none; }
  a.item:hover { background: var(--well); }
  .main { min-width: 0; }
  .block { display: block; }
  .r { text-align: end; }
  @media (max-width: 760px) { a.item { grid-template-columns: 36px minmax(0, 1fr) auto; } .when { display: none; } }
</style>
