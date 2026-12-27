<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import AgentAccess from "../components/AgentAccess.svelte";
  import User from "../components/User.svelte";
  import { del, enc, get, post, put } from "../lib/api";
  import { ago, date, dateTime } from "../lib/format";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Agent, AgentsView } from "../lib/types";
  import { Action, ask, copy, query, withReauth } from "../lib/ui.svelte";

  const owner = $derived(session.can("admins.manage"));
  const agents = query(["agents"], () => get<AgentsView>("/agents", { all: owner ? "true" : undefined }), () => 30_000);
  const act = new Action();
  const mine = $derived((agents.data?.items ?? []).filter((a) => a.pubkey === session.me?.pubkey));
  const others = $derived((agents.data?.items ?? []).filter((a) => a.pubkey !== session.me?.pubkey));

  let adding = $state(false);
  let name = $state("");
  let access = $state<"read" | "write" | null>(null);
  let sensitive = $state(false);
  let days = $state("90");
  let made = $state<{ key: string; name: string } | null>(null);
  const start = () => { [name, access, sensitive, days, adding] = ["", null, false, "90", true]; };
  async function create() {
    if (!access || !name.trim()) return;
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => post<{ key: string; item: Agent }>("/agents/keys", { name: name.trim(), access, sensitive, expiresDays: days ? Number(days) : null, currentPassword })), { keys: ["agents"] });
    if (r?.value) [made, adding] = [{ key: r.value.key, name: r.value.item.name }, false];
  }
  const allow = () => act.run(() => put(`/users/${session.me!.pubkey}/mcp`, { enabled: true }), { done: "Agents turned on for you", keys: ["agents", "users"] });
  async function end(a: Agent) {
    if (await ask({ title: `Disconnect “${a.name}”?`, text: "It loses access right away.", confirm: "Disconnect", danger: true })) await act.run(() => del(`/agents/${enc(a.id)}`), { done: "Disconnected", keys: ["agents"] });
  }
</script>

{#snippet row(a: Agent, who: boolean)}
  <li class="item row wrap">
    <div class="grow stack tight">
      <p class="row wrap"><span class="strong any">{a.name}</span><span class="tag">{a.kind === "key" ? "API key" : "Signed in"}</span><span class="tag {a.write ? 'sea' : ''}">{a.write ? "Full access" : "Read only"}</span>{#if a.sensitive}<span class="tag warn">Sensitive</span>{/if}</p>
      <p class="hint" title={a.lastUsedAt ? dateTime(a.lastUsedAt) : undefined}>{a.lastUsedAt ? `Last used ${ago(a.lastUsedAt)}${a.lastIp ? ` from ${a.lastIp}` : ""}` : "Not used yet"}, added {date(a.createdAt)}{a.kind === "key" ? (a.expiresAt ? `, expires ${date(a.expiresAt)}` : ", never expires") : ""}</p>
    </div>
    {#if who}<User pubkey={a.pubkey} size={22} />{/if}
    <button type="button" class="btn sm" disabled={act.busy} onclick={() => end(a)}>Disconnect</button>
  </li>
{/snippet}

<div class="page loose">
  <div class="stack tight"><h1>Agents</h1><p class="dim measure">Let an AI assistant such as Claude manage this relay for you, through the Model Context Protocol (MCP). It can never do more than you can, and the audit log shows what it did.</p></div>
  {#if agents.error && !agents.data}<Failed error={agents.error} retry={agents.reload} />
  {:else if !agents.data}<Loading />
  {:else}
    {const d = $derived(agents.data)}
    {#if !d.enabled}
      <div class="note row wrap measure"><p class="grow">{owner ? "Agents are turned off for you." : "Agents are turned off for you. An owner can turn them on under Admins."}</p>{#if owner}<button type="button" class="btn main sm" disabled={act.busy} onclick={allow}>Turn on for me</button>{/if}</div>
    {:else}
      <section class="stack measure">
        <h2>Connect an agent</h2>
        <p>Add this address to it as an MCP server or connector. It opens this panel, where you choose what it may do.</p>
        <div class="row wrap"><code class="address any">{d.url}</code><button type="button" class="btn sm" onclick={() => copy(d.url, "Address copied")}>Copy</button></div>
        <p class="hint">In Claude Code: <code class="any">claude mcp add --transport http relay {d.url}</code></p>
      </section>
    {/if}
    <section class="stack">
      <div class="head"><h2>Your connections</h2>{#if d.enabled}<button type="button" class="btn" onclick={start}>Create API key</button>{/if}</div>
      {#if mine.length}<ul class="list">{#each mine as a (a.id)}{@render row(a, false)}{/each}</ul>
      {:else}<p class="dim">None yet.{d.enabled ? " API keys are for agents that can’t open a sign-in page." : ""}</p>{/if}
    </section>
    {#if others.length}<section class="stack"><h2>Other admins’ connections</h2><ul class="list">{#each others as a (a.id)}{@render row(a, true)}{/each}</ul></section>{/if}
    {#if owner}<p class="dim">Choose who may use agents under <a href={href("/admins")}>Admins</a>.</p>{/if}
  {/if}
</div>

{#if adding}
  <Dialog title="Create API key" text="For agents that can’t sign in by themselves." onclose={() => (adding = false)} onsubmit={create}>
    <div class="field"><label for="kn">Name</label><input id="kn" class="input" data-focus autocomplete="off" maxlength="80" placeholder="Which agent or script uses it" bind:value={name} /></div>
    <AgentAccess bind:access bind:sensitive />
    <div class="field"><label for="kd">Expires</label><select id="kd" class="select" bind:value={days}><option value="30">In 30 days</option><option value="90">In 90 days</option><option value="365">In a year</option><option value="">Never</option></select></div>
    {#snippet actions()}<button class="btn main" disabled={!name.trim() || !access || act.busy}>Create key</button>{/snippet}
  </Dialog>
{/if}
{#if made}
  {const key = $derived(made.key)}
  <Dialog title="Key for “{made.name}”" text="Copy it now; it isn’t shown again. Whoever has it can use the relay as you." onclose={() => (made = null)}>
    <code class="address any">{key}</code>
    <p class="hint">Send it with every request as the header <code class="any">Authorization: Bearer …</code>, or <code>X-API-Key</code>.</p>
    {#snippet actions()}<button type="button" class="btn" onclick={() => (made = null)}>Done</button><button type="button" class="btn main" onclick={() => copy(key, "Key copied")}>Copy key</button>{/snippet}
  </Dialog>
{/if}

<style>
  .measure { max-width: 72ch; }
  .address { padding: 8px 11px; border-radius: 7px; background: var(--well); }
  .list { max-width: 820px; }
</style>
