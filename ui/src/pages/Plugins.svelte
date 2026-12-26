<script lang="ts">
  import Empty from "../components/Empty.svelte";
  import Failed from "../components/Failed.svelte";
  import Loading from "../components/Loading.svelte";
  import { enc, items } from "../lib/api";
  import { PLUGIN_STATE, togglePlugin } from "../lib/plugins";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Plugin } from "../lib/types";
  import { Action, query } from "../lib/ui.svelte";

  const plugins = query(["plugins"], () => items<Plugin>("/plugins"));
  const act = new Action();
</script>

<div class="page">
  <h1>Plugins</h1>
  {#if plugins.error && !plugins.data}<Failed error={plugins.error} retry={plugins.reload} />
  {:else if !plugins.data}<Loading rows={3} />
  {:else if !plugins.data.length}<Empty title="No plugins installed" text="Put a plugin’s .wasm file in the relay’s plugin folder and restart the relay." />
  {:else}
    <ul class="list">
      {#each plugins.data as p (p.name)}
        <li class="item row top">
          <div class="grow stack tight">
            <div class="row wrap"><a class="strong" href={href(`/plugins/${enc(p.name)}`)}>{p.name}</a><span class="dim small num">{p.version}</span><span class="tag {PLUGIN_STATE[p.status][0]}">{PLUGIN_STATE[p.status][1]}</span></div>
            <p class="dim measure">{p.description || "No description"}</p>
            {#if p.error}<pre class="note bad small">{p.error}</pre>{/if}
          </div>
          <input class="switch" type="checkbox" role="switch" aria-label="Run {p.name}" checked={p.enabled} disabled={!session.can("plugins.manage") || act.busy} onchange={(e) => togglePlugin(act, p.name, e.currentTarget)} />
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .item { padding: 14px 0; }
  .measure { max-width: 72ch; }
</style>
