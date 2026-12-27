<script lang="ts">
  import AgentAccess from "../components/AgentAccess.svelte";
  import Loading from "../components/Loading.svelte";
  import User from "../components/User.svelte";
  import { get, post, put } from "../lib/api";
  import { roleName } from "../lib/people";
  import { router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { AgentRequest } from "../lib/types";
  import { Action, message, query, withReauth } from "../lib/ui.svelte";

  const me = $derived(session.me!);
  const request = query(["agent-request"], () => get<AgentRequest>("/agents/request", Object.fromEntries(router.query)));
  const act = new Action();
  let access = $state<"read" | "write" | null>(null);
  let sensitive = $state(false);
  let done = $state<"allowed" | "denied" | null>(null);
  async function answer(allow: boolean) {
    const q = Object.fromEntries(router.query);
    const send = (currentPassword?: string) => post<{ location: string }>("/agents/answer", { ...q, allow, access, sensitive, currentPassword });
    const r = await act.run(() => (allow ? withReauth(me.hasPassword, send) : send()));
    if (!r?.value) return;
    done = allow ? "allowed" : "denied";
    location.href = r.value.location;
  }
  const turnOn = () => act.run(() => put(`/users/${me.pubkey}/mcp`, { enabled: true }), { keys: ["agent-request", "agents"] });
</script>

<div class="page narrow">
  {#if request.error && !request.data}
    <h1>This request can’t be answered</h1>
    <p class="note bad" role="alert">{message(request.error)}</p>
    <p class="dim">Go back to the app and try to connect again.</p>
  {:else if !request.data}<h1>Connect an agent</h1><Loading rows={3} />
  {:else}
    {const a = $derived(request.data)}
    {const name = $derived(a.name || a.host)}
    <h1 class="any">{done ? (done === "allowed" ? `${name} is connected` : "Request refused") : `Let ${name} manage this relay?`}</h1>
    {#if done}<p class="dim">Return to the app. You can close this page.</p>
    {:else}
      <dl class="facts">
        <dt>Acts as</dt><dd><User pubkey={me.pubkey} profile={me.profile} size={28} sub={roleName(me.role)} /></dd>
        <dt>Sends you back to</dt><dd class="any">{a.local ? "An app on this computer" : a.host}</dd>
        {#if a.site}<dt>Published by</dt><dd class="any">{a.site}</dd>{/if}
      </dl>
      {#if !a.site}<p class="note">The app chose the name “{name}” itself. Only go on if you just started this from an app you trust.</p>{/if}
      {#if !a.enabled}
        <div class="note warn row wrap"><p class="grow">{session.can("admins.manage") ? "Agents are turned off for you." : "Agents are turned off for you. Ask an owner to turn them on under Admins, then try again."}</p>{#if session.can("admins.manage")}<button type="button" class="btn sm" disabled={act.busy} onclick={turnOn}>Turn on for me</button>{/if}</div>
      {:else}<AgentAccess bind:access bind:sensitive />{/if}
      <div class="row"><button type="button" class="btn" disabled={act.busy} onclick={() => answer(false)}>Refuse</button><button type="button" class="btn main" disabled={!a.enabled || !access || act.busy} onclick={() => answer(true)}>Allow</button></div>
      <p class="hint">You can end this at any time under Agents.</p>
    {/if}
  {/if}
</div>

<style>
  .narrow { max-width: 560px; }
</style>
