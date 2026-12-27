<script lang="ts">
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import { get } from "../lib/api";
  import { bytes, duration, num } from "../lib/format";
  import { safeUrl } from "../lib/media";
  import { npub } from "../lib/nostr";
  import type { SystemInfo } from "../lib/types";
  import { copy, query } from "../lib/ui.svelte";

  const sys = query(["system"], () => get<SystemInfo>("/system"), () => 30_000);
  const NIPS: Record<number, string> = {
    1: "Events and subscriptions", 2: "Follow lists", 4: "Encrypted messages (old)", 5: "Names", 9: "Deletion", 11: "Relay info", 13: "Proof of work", 17: "Private messages", 28: "Public channels", 29: "Groups", 40: "Expiring events",
    42: "Signing in", 45: "Counting", 50: "Search", 56: "Reports", 59: "Gift wraps", 62: "Request to vanish", 65: "Relay lists", 70: "Protected events", 77: "Set sync", 86: "Relay management", 98: "HTTP signing",
  };
</script>

<div class="page loose">
  <h1>System</h1>
  {#if sys.error && !sys.data}<Failed error={sys.error} retry={sys.reload} />
  {:else if !sys.data}<Loading />
  {:else}
    {const s = $derived(sys.data)}
    <div class="cols">
      <section class="stack">
        <h2>Relay</h2>
        <dl class="facts">
          <dt>Name</dt><dd class="any">{s.name}</dd>
          <dt>Version</dt><dd class="num">beamhop {s.version}</dd>
          <dt>Running for</dt><dd>{duration(s.uptimeSec)}</dd>
          <dt>Clients connect to</dt><dd class="any"><button type="button" class="link" title="Copy address" onclick={() => copy(s.wsUrl, "Address copied")}>{s.wsUrl}</button></dd>
          <dt>Web address</dt><dd class="any"><a href={safeUrl(s.publicUrl)} target="_blank" rel="noreferrer">{s.publicUrl}</a></dd>
          <dt>Relay’s own key</dt><dd class="any"><button type="button" class="link mono small" title="Copy npub" onclick={() => copy(npub(s.relayPubkey), "npub copied")}>{npub(s.relayPubkey)}</button></dd>
        </dl>
      </section>
      <section class="stack">
        <h2>Resources</h2>
        <dl class="facts">
          <dt>Stored events</dt><dd class="num">{num(s.events)}</dd>
          <dt>Database</dt><dd class="num">{bytes(s.dbBytes)} ({s.dbEngine === "postgres" ? "Postgres" : "built-in"})</dd>
          <dt>Memory in use</dt><dd class="num">{bytes(s.memoryPrivate)}</dd>
          <dt>With cached data</dt><dd class="num">{bytes(s.memoryRss)}<p class="hint">The system takes the cached part back when something else needs it.</p></dd>
          <dt>CPU cores</dt><dd class="num">{num(s.cpus)}</dd>
        </dl>
      </section>
      <section class="stack">
        <h2>Features</h2>
        <ul class="stack feats">
          {#each [["Media server", s.blossomEnabled, "Turned off under Storage"], ["Search", s.searchEnabled, "Turned off in the settings"], ["Countries of clients", s.geoipEnabled, "No location database, add one under Server"], ["Push notifications", s.pushEnabled, "Not available"]] as const as [name, on, why]}
            <li class="row top"><span class={on ? "ok" : "dim"}><Icon name={on ? "check" : "minus"} /></span><span>{name}{#if !on}<br /><span class="hint">{why}</span>{/if}</span></li>
          {/each}
        </ul>
      </section>
    </div>
    <section class="stack">
      <h2>Supported NIPs</h2>
      <ul class="nips">{#each s.nips.toSorted((a, b) => a - b) as n (n)}<li><a class="num" href="https://github.com/nostr-protocol/nips/blob/master/{String(n).padStart(2, '0')}.md" target="_blank" rel="noreferrer">{String(n).padStart(2, "0")}</a> <span class="dim">{NIPS[n] ?? ""}</span></li>{/each}</ul>
    </section>
  {/if}
</div>

<style>
  .feats { gap: 9px; }
  .nips { display: grid; grid-template-columns: repeat(auto-fill, minmax(210px, 1fr)); gap: 6px 20px; }
</style>
