<script lang="ts">
  import { patch } from "../lib/api";
  import type { Field, Values } from "../lib/fields";
  import { session } from "../lib/session.svelte";
  import type { ServerView } from "../lib/types";
  import { Action, ask, refresh, withReauth } from "../lib/ui.svelte";
  import Fields from "./Fields.svelte";
  import SaveBar from "./SaveBar.svelte";

  /** Server settings by section. Keys may be nested one level: "blossom.enabled". */
  let { server, sections, onsaved }: { server: ServerView; sections: { title: string; text?: string; fields: Field[] }[]; onsaved: (v: ServerView) => void } = $props();
  const act = new Action();
  const fields = $derived(sections.flatMap((s) => s.fields));
  const at = (k: string) => k.split(".").reduce<any>((v, p) => v?.[p], server.values);
  const saved = $derived(Object.fromEntries(fields.map((f) => [f.key, f.key === "metricsToken" ? "" : at(f.key)])));
  let draft = $state.raw<Values>({});
  const values = $derived({ ...saved, ...draft });
  const changes = $derived(Object.entries(draft).filter(([k, v]) => JSON.stringify(v) !== JSON.stringify(saved[k])));
  const here = $derived(fields.filter((f) => server.changed.includes(f.key)));

  const nest = (list: [string, unknown][]) => {
    const out: Record<string, any> = {};
    for (const [k, v] of list) {
      const [a, b] = k.split(".");
      if (b) (out[a] ??= {})[b] = v;
      else out[a] = v;
    }
    return out;
  };
  async function send(list: [string, unknown][], done: string) {
    if (list.some(([k]) => k === "publicUrl") && !(await ask({ title: "Change the relay’s address?", text: "Clients must be able to reach the relay there. Passkeys belong to an address, so existing ones stop working if the host name changes; sign in with a key or password instead.", confirm: "Change address" }))) return;
    const r = await act.run(() => withReauth(!!session.me?.hasPassword, (currentPassword) => patch<ServerView>("/server", { values: nest(list), currentPassword })), { done: (r) => (r ? done : undefined) });
    if (!r?.value) return;
    onsaved(r.value);
    draft = {};
    refresh("system", "storage");
  }
</script>

<form class="stack loose" onsubmit={(e) => { e.preventDefault(); void send(changes, "Saved, in use now"); }}>
  {#each sections as s (s.title)}
    <section class="stack">
      <h2>{s.title}</h2>
      {#if s.text}<p class="dim">{s.text}</p>{/if}
      <Fields fields={s.fields} bind:values={() => values, (v) => (draft = v)} />
    </section>
  {/each}
  {#if here.length}
    <div class="stack tight">
      <p class="hint">Set here instead of in the relay’s configuration. Choose one to use the configured value again:</p>
      <div class="row wrap">{#each here as f (f.key)}<button type="button" class="tag" disabled={act.busy} onclick={() => send([[f.key, null]], `${f.label}: back to the configuration`)}>{f.label} ×</button>{/each}</div>
    </div>
  {/if}
  <SaveBar dirty={changes.length > 0} busy={act.busy} discard={() => (draft = {})} />
</form>

<style>
  form { max-width: 820px; }
</style>
