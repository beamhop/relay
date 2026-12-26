<script lang="ts">
  import Failed from "../components/Failed.svelte";
  import Fields from "../components/Fields.svelte";
  import Loading from "../components/Loading.svelte";
  import Retention from "../components/Retention.svelte";
  import SaveBar from "../components/SaveBar.svelte";
  import WordFilters from "../components/WordFilters.svelte";
  import { get, patch } from "../lib/api";
  import type { Values } from "../lib/fields";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import { SECTIONS } from "../lib/settings";
  import type { Settings } from "../lib/types";
  import { Action, query } from "../lib/ui.svelte";

  let { section = "info" }: { section?: string } = $props();
  const s = $derived(SECTIONS.find((x) => x.key === section));
  const settings = query(["settings"], () => get<{ settings: Settings }>("/settings"));
  const edit = $derived(session.can("settings.edit"));
  const act = new Action();
  // edits belong to the section they were made in
  let draft = $state.raw<{ key: string; values: Values } | null>(null);
  const saved = $derived(settings.data?.settings[section] as Values | undefined);
  const values = $derived(draft?.key === section ? draft.values : saved);
  const dirty = $derived(draft?.key === section && JSON.stringify(draft.values) !== JSON.stringify(saved));
  const set = (v: Values) => (draft = { key: section, values: v });

  async function save() {
    if (!draft) return;
    const body = { [draft.key]: draft.values };
    const r = await act.run(() => patch<{ settings: Settings }>("/settings", body), { done: "Settings saved" });
    if (!r) return;
    draft = null;
    if (r.value?.settings) settings.data = r.value;
    else settings.reload();
  }
</script>

<div class="page">
  <h1>Settings</h1>
  <div class="cols-nav">
    <nav aria-label="Settings sections">{#each SECTIONS as x (x.key)}<a href={href(`/settings/${x.key}`)} aria-current={x.key === section ? "page" : undefined} {@attach (el) => { if (x.key === section) el.parentElement!.scrollLeft = el.offsetLeft - 80; }}>{x.title}</a>{/each}</nav>
    {#if !s}<p>There is no such section.</p>
    {:else if settings.error && !settings.data}<Failed error={settings.error} retry={settings.reload} />
    {:else if !values}<Loading />
    {:else}
      <form class="stack loose" onsubmit={(e) => { e.preventDefault(); void save(); }}>
        <div class="stack tight"><h2>{s.title}</h2><p class="dim">{s.text}</p>{#if !edit}<p class="note">Your role can read the settings but not change them.</p>{/if}</div>
        {#each s.groups as g}
          <section class="stack">
            {#if g.title}<h3>{g.title}</h3>{/if}
            {#if g.hint}<p class="hint">{g.hint}</p>{/if}
            <Fields fields={g.fields} disabled={!edit} bind:values={() => values!, set} />
          </section>
        {/each}
        {#if section === "moderation"}<WordFilters disabled={!edit} bind:value={() => values!.wordFilters ?? [], (v) => set({ ...values, wordFilters: v })} />{/if}
        {#if section === "retention"}<Retention disabled={!edit} bind:value={() => values!.rules ?? [], (v) => set({ ...values, rules: v })} />{/if}
        <SaveBar {dirty} busy={act.busy} discard={() => (draft = null)} />
      </form>
    {/if}
  </div>
</div>

<style>
  .cols-nav { display: grid; grid-template-columns: 160px minmax(0, 780px); gap: 44px; align-items: start; }
  nav { position: sticky; top: 24px; display: grid; }
  nav a { padding: 7px 0 7px 12px; border-inline-start: 2px solid var(--line); color: var(--dim); text-decoration: none; }
  nav a:hover { color: var(--ink); }
  nav a[aria-current] { color: var(--ink); font-weight: 700; border-color: var(--beam); }
  @media (max-width: 900px) {
    .cols-nav { grid-template-columns: minmax(0, 1fr); gap: 20px; }
    nav { position: static; display: flex; gap: 20px; overflow-x: auto; border-bottom: 1px solid var(--line); scrollbar-width: none; margin-inline: -16px; padding-inline: 16px; }
    nav a { flex: none; padding: 8px 0; border: 0; border-bottom: 2px solid transparent; }
  }
</style>
