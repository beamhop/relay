<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import User from "../components/User.svelte";
  import { items, put } from "../lib/api";
  import { ago } from "../lib/format";
  import { nameOf, parsePubkey } from "../lib/nostr";
  import { roleName, ROLES, setRole } from "../lib/people";
  import { session } from "../lib/session.svelte";
  import type { Role, User as Admin } from "../lib/types";
  import { Action, ask, query } from "../lib/ui.svelte";

  const admins = query(["users"], () => items<Admin>("/admins"));
  const order = ROLES.map((r) => r.value);
  const list = $derived((admins.data ?? []).toSorted((a, b) => order.indexOf(a.role!) - order.indexOf(b.role!)));
  const manage = $derived(session.can("admins.manage"));
  const act = new Action();
  async function agents(u: Admin, el: HTMLInputElement) {
    const on = el.checked;
    const ok = (on || (await ask({ title: `Turn agents off for ${nameOf(u.pubkey, u.profile)}?`, text: "Their connected agents and API keys stop working for good.", confirm: "Turn off", danger: true })))
      && (await act.run(() => put(`/users/${u.pubkey}/mcp`, { enabled: on }), { done: on ? "Agents turned on" : "Agents turned off", keys: ["users", "agents"] }));
    if (!ok) el.checked = !on;
  }
  let adding = $state(false);
  let who = $state("");
  let role = $state<Role>("moderator");
  const pubkey = $derived(parsePubkey(who));

  // what each role may do, in the words of this panel
  const CAN: [string, Role][] = [
    ["See the dashboard, users, events, reports, media, groups, settings and plugins", "viewer"], ["Ban, mute and edit users", "moderator"], ["Delete events", "moderator"], ["Resolve reports", "moderator"],
    ["Approve and delete media", "moderator"], ["Create invites", "moderator"], ["Disconnect clients and set IP rules", "admin"], ["Delete users and groups", "admin"], ["Import and export events", "admin"],
    ["Change settings and plugins", "admin"], ["Read the audit log", "admin"], ["Give and remove roles", "owner"],
  ];
  const has = (r: Role, need: Role) => order.indexOf(r) <= order.indexOf(need);
</script>

<div class="page loose">
  <div class="stack">
    <div class="head"><h1>Admins</h1>{#if manage}<button type="button" class="btn main" onclick={() => (adding = true)}><Icon name="plus" />Add admin</button>{/if}</div>
    {#if admins.error && !admins.data}<Failed error={admins.error} retry={admins.reload} />
    {:else if !admins.data}<Loading rows={3} />
    {:else}
      <ul class="list">
        {#each list as u (u.pubkey)}
          <li class="item row wrap">
            <div class="grow"><User pubkey={u.pubkey} profile={u.profile} sub={u.pubkey === session.me?.pubkey ? "You" : `Last seen ${ago(u.lastSeenAt)}`} /></div>
            {#if manage}<label class="row small dim agents" title="May connect AI agents that act with this person’s role"><input class="switch" type="checkbox" role="switch" aria-label="Agents for {nameOf(u.pubkey, u.profile)}" checked={!!u.mcp} disabled={act.busy} onchange={(e) => agents(u, e.currentTarget)} />Agents</label>{/if}
            {#if manage && u.pubkey !== session.me?.pubkey}
              <select class="select auto" aria-label="Role" disabled={act.busy} value={u.role} onchange={async (e) => { const el = e.currentTarget; if (!(await setRole(act, u, (el.value || null) as Role | null))) el.value = u.role!; }}>
                {#each ROLES as r}<option value={r.value}>{r.label}</option>{/each}<option value="">Remove…</option>
              </select>
            {:else}<span class="tag sea">{roleName(u.role!)}</span>{/if}
          </li>
        {/each}
      </ul>
    {/if}
  </div>
  <section class="stack">
    <h2>What each role can do</h2>
    <div class="scroll">
      <table class="table">
        <thead><tr><th><span class="sr">Permission</span></th>{#each ROLES as r}<th class="c">{r.label}</th>{/each}</tr></thead>
        <tbody>{#each CAN as [what, need]}<tr><td>{what}</td>{#each ROLES as r}<td class="c">{#if has(r.value, need)}<span class="yes"><Icon name="check" size={16} /></span><span class="sr">Yes</span>{:else}<span class="sr">No</span>{/if}</td>{/each}</tr>{/each}</tbody>
      </table>
    </div>
  </section>
</div>
{#if adding}
  <Dialog title="Add admin" text="They sign in with their Nostr key and can add a password or passkey later." onclose={() => (adding = false)} onsubmit={async () => { if (pubkey && (await setRole(act, { pubkey }, role))) [adding, who] = [false, ""]; }}>
    <div class="field">
      <label for="pk">npub or hex key</label><input id="pk" class="input" data-focus autocapitalize="off" autocomplete="off" placeholder="npub1…" aria-invalid={!!who.trim() && !pubkey} bind:value={who} />
      {#if who.trim() && !pubkey}<p class="hint bad">This isn’t a valid npub or hex key.</p>{/if}
    </div>
    <fieldset class="stack"><legend class="label">Role</legend>{#each ROLES as r}<label class="check"><input type="radio" value={r.value} bind:group={role} /><span>{r.label}<br /><span class="hint">{r.text}</span></span></label>{/each}</fieldset>
    {#snippet actions()}<button class="btn main" disabled={!pubkey || act.busy}>Add admin</button>{/snippet}
  </Dialog>
{/if}

<style>
  .c { text-align: center !important; }
  .yes { display: inline-block; color: var(--ok); }
  .scroll { overflow-x: auto; }
  legend { margin-bottom: 8px; }
  @media (max-width: 760px) { .table th, .table td { padding-inline-end: 8px; font-size: 12.5px; } }
</style>
