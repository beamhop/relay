<script lang="ts">
  import Empty from "../components/Empty.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import { del, enc, items, upload } from "../lib/api";
  import { PLUGIN_STATE, togglePlugin } from "../lib/plugins";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Plugin } from "../lib/types";
  import { Action, ask, query } from "../lib/ui.svelte";

  const plugins = query(["plugins"], () => items<Plugin>("/plugins"));
  const act = new Action();
  const manage = $derived(session.can("plugins.manage"));
  let file = $state<HTMLInputElement>()!;
  async function install(f: File | undefined) {
    file.value = "";
    if (!f) return;
    const name = f.name.replace(/\.wasm$/i, "").toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 64);
    const old = plugins.data?.find((p) => p.name === name);
    if (!(await ask({ title: old ? `Replace “${name}”?` : `Install “${name}”?`, text: `Plugins decide what happens to events, so only use ones you trust.${old ? " Its settings are kept." : " It stays off until you turn it on."}`, confirm: old ? "Replace" : "Install" }))) return;
    await act.run(() => upload(`/plugins/${enc(name)}`, f), { done: old ? "Plugin replaced" : "Plugin installed", keys: ["plugins"] });
  }
  async function remove(name: string) {
    if (await ask({ title: `Remove “${name}”?`, text: "Its settings and stored data are deleted too.", confirm: "Remove", danger: true })) await act.run(() => del(`/plugins/${enc(name)}`), { done: "Plugin removed", keys: ["plugins"] });
  }
</script>

<div class="page">
  <div class="head"><h1>Plugins</h1>{#if manage}<button type="button" class="btn" disabled={act.busy} onclick={() => file.click()}>Install…</button>{/if}<input type="file" accept=".wasm" hidden aria-label="Plugin file" bind:this={file} onchange={() => install(file.files?.[0])} /></div>
  {#if plugins.error && !plugins.data}<Failed error={plugins.error} retry={plugins.reload} />
  {:else if !plugins.data}<Loading rows={3} />
  {:else if !plugins.data.length}<Empty title="No plugins installed" text="Install a plugin’s .wasm file to add your own rules for events." />
  {:else}
    <ul class="list">
      {#each plugins.data as p (p.name)}
        <li class="item row top">
          <div class="grow stack tight">
            <div class="row wrap"><a class="strong" href={href(`/plugins/${enc(p.name)}`)}>{p.name}</a><span class="dim small num">{p.version}</span><span class="tag {PLUGIN_STATE[p.status][0]}">{PLUGIN_STATE[p.status][1]}</span></div>
            <p class="dim measure">{p.description || "No description"}</p>
            {#if p.error}<pre class="note bad small">{p.error}</pre>{/if}
          </div>
          {#if manage && p.uploaded}<button type="button" class="btn plain icon sm" aria-label="Remove {p.name}" disabled={act.busy} onclick={() => remove(p.name)}><Icon name="trash" size={16} /></button>{/if}
          <input class="switch" type="checkbox" role="switch" aria-label="Run {p.name}" checked={p.enabled} disabled={!manage || act.busy} onchange={(e) => togglePlugin(act, p.name, e.currentTarget)} />
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .item { padding: 14px 0; }
  .measure { max-width: 72ch; }
</style>
