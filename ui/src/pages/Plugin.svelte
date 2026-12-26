<script lang="ts">
  import Failed from "../components/Failed.svelte";
  import Fields from "../components/Fields.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import SaveBar from "../components/SaveBar.svelte";
  import { enc, get, items, patch } from "../lib/api";
  import { schemaFields, type Values } from "../lib/fields";
  import { PLUGIN_STATE, togglePlugin } from "../lib/plugins";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { JsonSchema, Plugin } from "../lib/types";
  import { Action, query } from "../lib/ui.svelte";

  let { name }: { name: string } = $props();
  const plugins = query(["plugins"], () => items<Plugin>("/plugins"));
  const p = $derived(plugins.data?.find((x) => x.name === name));
  const settings = query([], () => get<{ values: Values; schema?: JsonSchema }>(`/plugins/${enc(name)}/settings`));
  const fields = $derived(schemaFields(settings.data?.schema ?? p?.settingsSchema ?? {}));
  const manage = $derived(session.can("plugins.manage"));
  const act = new Action();
  let draft = $state.raw<Values | null>(null);
  async function save() {
    if (!draft) return;
    const values = draft;
    if (!(await act.run(() => patch(`/plugins/${enc(name)}/settings`, { values }), { done: "Settings saved", keys: ["plugins"] }))) return;
    settings.data = { ...settings.data, values };
    draft = null;
    settings.reload();
  }
</script>

<div class="page">
  <a class="back" href={href("/plugins")}><Icon name="back" size={16} />Plugins</a>
  {#if plugins.error && !plugins.data}<Failed error={plugins.error} retry={plugins.reload} />
  {:else if !plugins.data}<Loading rows={3} />
  {:else if !p}<div class="stack"><h1>{name}</h1><p>This plugin isn’t installed.</p></div>
  {:else}
    <header class="row top">
      <div class="grow stack tight"><div class="row wrap"><h1>{p.name}</h1><span class="dim num">{p.version}</span><span class="tag {PLUGIN_STATE[p.status][0]}">{PLUGIN_STATE[p.status][1]}</span></div><p class="dim">{p.description}</p></div>
      <input class="switch" type="checkbox" role="switch" aria-label="Run this plugin" checked={p.enabled} disabled={!manage || act.busy} onchange={(e) => togglePlugin(act, p.name, e.currentTarget)} />
    </header>
    {#if p.error}<pre class="note bad">{p.error}</pre>{/if}
    <section class="stack">
      <h2>Settings</h2>
      {#if settings.error}<Failed error={settings.error} retry={settings.reload} />
      {:else if !settings.data}<Loading rows={3} />
      {:else if !fields.length}<p class="dim">This plugin has no settings.</p>
      {:else}
        <form class="stack" onsubmit={(e) => { e.preventDefault(); void save(); }}>
          <Fields {fields} disabled={!manage} bind:values={() => draft ?? settings.data!.values, (v) => (draft = v)} />
          <SaveBar dirty={!!draft} busy={act.busy} discard={() => (draft = null)} />
        </form>
      {/if}
    </section>
  {/if}
</div>

<style>
  .back { display: inline-flex; gap: 5px; align-items: center; justify-self: start; text-decoration: none; margin-bottom: -10px; }
  form { max-width: 760px; }
</style>
