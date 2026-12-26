<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Empty from "../components/Empty.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import Swipe from "../components/Swipe.svelte";
  import { ApiError, del, enc, items, post } from "../lib/api";
  import { ago, dateTime } from "../lib/format";
  import { cidrKey, coverage, validCidr } from "../lib/ip";
  import type { IpRule } from "../lib/types";
  import { Action, ask, query } from "../lib/ui.svelte";

  const rules = query(["ip"], () => items<IpRule>("/ip-rules"));
  const act = new Action();
  let find = $state("");
  const list = $derived((rules.data ?? []).filter((r) => `${r.cidr} ${r.reason}`.toLowerCase().includes(find.toLowerCase())));
  let adding = $state(false);
  let cidr = $state("");
  let action = $state<"block" | "allow">("block");
  let reason = $state("");
  const valid = $derived(validCidr(cidr.trim()));
  const old = $derived(valid ? rules.data?.find((r) => cidrKey(r.cidr) === cidrKey(cidr)) : undefined);

  async function add() {
    if (!valid) return;
    const rule = { cidr: cidr.trim(), action, reason: reason.trim() };
    const r = await act.run(
      async () => {
        try {
          await post("/ip-rules", rule);
        } catch (e) {
          if (!(e instanceof ApiError && e.code === "broad_allow_rule")) throw e;
          const a = await ask({ title: "Allow this whole range?", text: `${rule.cidr} covers ${coverage(rule.cidr)}. None of them would be held to the per-address limits, and you couldn’t block any of them. Only do this for networks you run yourself.`, confirm: "Allow the range", danger: true });
          if (!a) return false;
          await post("/ip-rules", { ...rule, confirmBroad: true });
        }
        return true;
      },
      { done: (ok) => (ok ? "Rule added" : undefined), keys: ["ip"] },
    );
    if (r?.value) [adding, cidr, reason] = [false, "", ""];
  }
  async function remove(r: IpRule) {
    if (await ask({ title: `Remove the rule for ${r.cidr}?`, text: r.action === "block" ? "These addresses can connect again." : "These addresses are held to the normal limits again.", confirm: "Remove", danger: true }))
      await act.run(() => del(`/ip-rules/${enc(r.cidr)}`), { done: "Rule removed", keys: ["ip"] });
  }
</script>

<div class="page">
  <div class="head"><h1>IP rules</h1><button type="button" class="btn main" onclick={() => { adding = true; action = "block"; }}><Icon name="plus" />Add rule</button></div>
  {#if rules.error && !rules.data}<Failed error={rules.error} retry={rules.reload} />
  {:else if !rules.data}<Loading rows={4} />
  {:else if !rules.data.length}<Empty title="No IP rules" text="Block an address or range to keep it from connecting, or exempt your own servers from the per-address limits." />
  {:else}
    {#if rules.data.length > 6 || find}<input class="input search" type="search" aria-label="Filter rules" placeholder="Address or reason" bind:value={find} />{/if}
    <ul class="list">
      {#each list as r (r.cidr)}
        <li>
          <Swipe left={{ label: "Remove", tone: "bad", run: () => void remove(r) }}>
            <div class="item rule">
              <span class="tag {r.action === 'block' ? 'bad' : 'ok'}">{r.action === "block" ? "Blocked" : "Allowed"}</span><span class="mono strong any">{r.cidr}</span>
              <span class="dim any reason">{r.reason || "No reason"}</span><span class="dim small when" title={dateTime(r.createdAt)}>{ago(r.createdAt)}</span>
              <button type="button" class="btn plain icon sm" aria-label="Remove the rule for {r.cidr}" onclick={() => remove(r)}><Icon name="trash" /></button>
            </div>
          </Swipe>
        </li>
      {:else}<li><p class="item dim">No rule matches “{find}”.</p></li>{/each}
    </ul>
  {/if}
</div>
{#if adding}
  <Dialog title="Add IP rule" onclose={() => (adding = false)} onsubmit={add}>
    <div class="field">
      <label for="cidr">Address or range</label>
      <input id="cidr" class="input mono" data-focus autocapitalize="off" autocomplete="off" spellcheck="false" placeholder="203.0.113.0/24" aria-invalid={!!cidr.trim() && !valid} bind:value={cidr} />
      <p class={["hint", { bad: !!cidr.trim() && !valid }]}>{cidr.trim() ? (valid ? `Covers ${coverage(cidr.trim())}.` : "Enter an IPv4 or IPv6 address, or a range such as 2001:db8::/32.") : "IPv4 or IPv6."}</p>
    </div>
    <fieldset class="stack">
      <legend class="sr">What the rule does</legend>
      <label class="check"><input type="radio" value="block" bind:group={action} /><span>Block<br /><span class="hint">These addresses can’t connect.</span></span></label>
      <label class="check"><input type="radio" value="allow" bind:group={action} /><span>Allow<br /><span class="hint">Exempts these addresses from the per-address limits and from block rules. Everyone else can still connect.</span></span></label>
    </fieldset>
    <div class="field"><label for="reason">Reason (optional)</label><input id="reason" class="input" placeholder="Spam bot" bind:value={reason} /></div>
    {#if old}<p class="note warn">This replaces the existing {old.action} rule for {old.cidr}.</p>{/if}
    {#snippet actions()}<button class="btn main" disabled={!valid || act.busy}>{old ? "Replace rule" : "Add rule"}</button>{/snippet}
  </Dialog>
{/if}

<style>
  .search { max-width: 340px; }
  .rule { display: grid; grid-template-columns: 74px minmax(0, 230px) minmax(0, 1fr) auto auto; gap: 4px 16px; align-items: center; }
  .rule .tag { justify-self: start; }
  @media (max-width: 760px) { .rule { grid-template-columns: 74px minmax(0, 1fr) auto; } .reason { grid-column: 2; grid-row: 2; } .when { grid-column: 3; grid-row: 2; } .rule .btn { grid-column: 3; grid-row: 1; justify-self: end; } }
</style>
