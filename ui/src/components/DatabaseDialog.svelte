<script lang="ts">
  import { post, put } from "../lib/api";
  import type { Field, Values } from "../lib/fields";
  import { ms, plural } from "../lib/format";
  import { session } from "../lib/session.svelte";
  import type { DatabaseTest, DatabaseView } from "../lib/types";
  import { Action, message, toast, withReauth } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import Fields from "./Fields.svelte";

  let { view, onsaved, onclose }: { view: DatabaseView; onsaved: (v: DatabaseView) => void; onclose: () => void } = $props();
  // svelte-ignore state_referenced_locally
  const was = view.postgres;
  // svelte-ignore state_referenced_locally
  const active = view.engine === "postgres";
  let values = $state.raw<Values>({ url: was?.url ?? "", schema: was?.schema ?? "beamhop" });
  let tested = $state.raw<DatabaseTest | null>(null);
  let error = $state("");
  let existing = $state<"merge" | "erase" | null>(null);
  let copyOnly = $state(false);
  const act = new Action();
  const FIELDS: Field[] = [
    { key: "url", type: "text", label: "Address", placeholder: "postgres://user:password@host:5432/database?sslmode=require", hint: was?.passwordSet ? "The saved password isn’t shown. It’s used if you leave it out." : "The connection string your provider shows. Stored on the relay; the password is never shown again." },
    { key: "schema", type: "text", label: "Schema", placeholder: "beamhop", hint: "Keeps the relay’s tables apart from others in the same database. Made if it isn’t there." },
  ];
  const body = $derived({ url: String(values.url ?? "").trim(), schema: String(values.schema ?? "").trim() || "beamhop" });
  const foreign = $derived(tested?.holds && !tested.holds.own ? tested.holds : null);
  // a result belongs to the address it was for
  $effect(() => {
    void body;
    tested = null;
    error = "";
    existing = null;
  });

  const attempt = (f: () => Promise<void>) => act.run(async () => {
    error = "";
    try {
      await f();
    } catch (e) {
      error = message(e);
    }
  });
  const test = () => attempt(async () => {
    tested = null;
    tested = await post<DatabaseTest>("/database/test", body);
  });
  const save = () => attempt(async () => {
    tested ??= await post<DatabaseTest>("/database/test", body);
    // the choice has to be made first
    if (foreign && !active && (!existing || foreign.busy)) return;
    const r = await withReauth(!!session.me?.hasPassword, (currentPassword) => put<DatabaseView>("/database", { to: "postgres", ...body, existing, switch: active || !copyOnly, currentPassword }));
    if (!r) return;
    toast("ok", active ? "Connection changed" : "Copying events");
    onsaved(r);
    onclose();
  });
</script>

<Dialog title={active ? "Change the connection" : "Move events to Postgres"} text={active ? "For a new password, or the same database at another address." : "All events are copied while the relay keeps running. It changes over once everything is there. Settings, people and groups stay in the built-in database."} wide {onclose} onsubmit={save}>
  <div class="rows"><Fields fields={FIELDS} bind:values /></div>
  {#if !active}
    <label class="check"><input type="checkbox" bind:checked={copyOnly} /><span>Only copy, don’t change over yet<span class="hint"><br />Changing over later copies just what’s new.</span></span></label>
  {/if}
  {#if tested}
    <div class="note stack" role="status">
      <p>Works. {tested.server} answers in {ms(tested.ms)}{tested.tls === "none" ? ", not encrypted" : tested.tls === "unverified" ? ", encrypted, but its certificate wasn’t checked" : ", encrypted"}.{tested.holds?.own ? ` It has an earlier copy of this relay’s events (${plural(tested.holds.events, "event")}), so only what changed is copied.` : ""}</p>
      {#if tested.ms > 20}<p>That’s far away. Every query waits for it, so a database in the same region would make the relay much quicker.</p>{/if}
    </div>
  {/if}
  {#if foreign && !active}
    {#if foreign.busy}<p class="note bad">Another relay is using this schema right now. Choose another one.</p>
    {:else}
      <fieldset class="stack">
        <legend class="label">There are {plural(foreign.events, "event")} of another relay in this schema</legend>
        <label class="check"><input type="radio" name="existing" value="merge" bind:group={existing} /><span>Take them over<span class="hint"><br />They’re added to this relay’s events.</span></span></label>
        <label class="check"><input type="radio" name="existing" value="erase" bind:group={existing} /><span>Delete them<span class="hint"><br />For good. Or choose another schema to keep both.</span></span></label>
      </fieldset>
    {/if}
  {/if}
  {#if error}<p class="note bad any" role="alert">{error}</p>{/if}
  {#snippet actions()}
    <button type="button" class="btn" disabled={act.busy || !body.url} onclick={test}>Test</button>
    <button class="btn main" disabled={act.busy || !body.url || (!!foreign && !active && (!existing || foreign.busy))}>{act.busy ? "Working…" : active ? "Use this connection" : copyOnly ? "Copy events" : "Move events"}</button>
  {/snippet}
</Dialog>

<style>
  /* addresses are long */
  .rows > :global(.fields) { grid-template-columns: minmax(0, 1fr); }
  fieldset { border: 0; padding: 0; margin: 0; }
</style>
