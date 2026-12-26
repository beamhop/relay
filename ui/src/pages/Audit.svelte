<script lang="ts">
  import Pages from "../components/Pages.svelte";
  import User from "../components/User.svelte";
  import { items } from "../lib/api";
  import { ago, dateTime } from "../lib/format";
  import { isHex, parsePubkey, shortHex } from "../lib/nostr";
  import { router } from "../lib/router.svelte";
  import type { AuditEntry } from "../lib/types";
  import { pages } from "../lib/ui.svelte";

  const LIMIT = 50;
  const q = $derived(Object.fromEntries(["actor", "action", "target"].map((k) => [k, router.query.get(k) ?? undefined])));
  const list = pages(["audit"], (e: AuditEntry) => e.id, async (before: number | undefined, signal) => {
    const got = await items<AuditEntry>("/audit", { ...q, before, limit: LIMIT }, signal);
    return { items: got, next: got.length < LIMIT ? undefined : got[got.length - 1].id };
  });
  const filtered = $derived(Object.values(q).some(Boolean));
  const detail = (e: AuditEntry) => Object.keys(e.details ?? {}).length > 0;
  const strong = (a: string) => /ban|delete|block|deny|revoke|remove|disconnect/.test(a) && !/unban|unblock/.test(a);
  function change(k: string, el: HTMLInputElement) {
    const v = el.value.trim();
    void router.set({ [k]: k === "action" ? v : (parsePubkey(v) ?? v) });
  }
</script>

<div class="page">
  <div class="head"><h1>Audit log</h1><p class="dim">Everything staff and plugins did, newest first.</p></div>
  <div class="row wrap">
    <input class="input f" type="search" aria-label="Who" placeholder="Who (npub, hex, system)" value={q.actor ?? ""} onchange={(e) => change("actor", e.currentTarget)} />
    <input class="input f" type="search" aria-label="Action" placeholder="Action (user.ban)" autocapitalize="off" value={q.action ?? ""} onchange={(e) => change("action", e.currentTarget)} />
    <input class="input f" type="search" aria-label="Target" placeholder="Target (npub, id, address)" value={q.target ?? ""} onchange={(e) => change("target", e.currentTarget)} />
    {#if filtered}<button type="button" class="link" onclick={() => router.set({ actor: "", action: "", target: "" })}>Clear</button>{/if}
  </div>
  <Pages {list} empty={filtered ? "Nothing matches" : "Nothing recorded yet"}>
    <ul class="list">
      {#each list.items as e (e.id)}
        <li class="item entry">
          <span class="who">{#if isHex(e.actor)}<User pubkey={e.actor} size={22} />{:else}<span class="strong any">{e.actor}</span>{/if}</span>
          <span class="what any"><button type="button" class="link mono {strong(e.action) ? 'bad' : ''}" title="Show only this action" onclick={() => router.set({ action: e.action })}>{e.action}</button>{#if e.target}{" "}<button type="button" class="target mono small" title="Show only this target" onclick={() => router.set({ target: e.target! })}>{shortHex(e.target, 10)}</button>{/if}</span>
          <span class="dim small when" title={dateTime(e.at)}>{ago(e.at)}{#if e.ip}<br /><span class="mono">{e.ip}</span>{/if}</span>
          {#if detail(e)}<details><summary class="small dim">Details</summary><pre class="note small">{JSON.stringify(e.details, null, 2)}</pre></details>{/if}
        </li>
      {/each}
    </ul>
  </Pages>
</div>

<style>
  .f { flex: 1 1 180px; max-width: 280px; }
  .entry { display: grid; grid-template-columns: 210px minmax(0, 1fr) 130px; gap: 4px 18px; align-items: center; }
  .target { border: 0; padding: 0; margin-inline-start: 8px; background: none; color: var(--dim); text-align: start; }
  .target:hover { color: var(--ink); text-decoration: underline; }
  .when { text-align: end; }
  details { grid-column: 2 / -1; }
  summary { cursor: pointer; width: max-content; }
  summary + pre { margin-top: 6px; }
  .link.bad { color: var(--bad); }
  @media (max-width: 760px) { .f { max-width: none; } .entry { grid-template-columns: minmax(0, 1fr) auto; } .what, details { grid-column: 1 / -1; } .when { grid-column: 2; grid-row: 1; } }
</style>
