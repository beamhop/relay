<script lang="ts">
  import EventContent from "../components/EventContent.svelte";
  import Failed from "../components/Failed.svelte";
  import Menu from "../components/Menu.svelte";
  import Pages from "../components/Pages.svelte";
  import SelectBar from "../components/SelectBar.svelte";
  import Swipe from "../components/Swipe.svelte";
  import User from "../components/User.svelte";
  import { enc, get, mediaUrl, post } from "../lib/api";
  import { ago, dateTime, num, plural } from "../lib/format";
  import { kindName, nameOf, shortHex } from "../lib/nostr";
  import { router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Paged, Report, ReportAction, ReportStatus } from "../lib/types";
  import { Action, ask, offsetPage, pages, query, selection, toast } from "../lib/ui.svelte";

  const TYPES = ["spam", "nudity", "illegal", "malware", "impersonation", "profanity", "other"];
  const status = $derived((["resolved", "dismissed"].includes(router.query.get("status") ?? "") ? router.query.get("status") : "open") as ReportStatus);
  const type = $derived(router.query.get("type") ?? undefined);
  const id = $derived(router.query.get("id") ?? undefined);
  const list = pages(["reports"], (r: Report) => r.id, (offset: number | undefined, signal) => get<Paged<Report>>("/reports", { status, type, limit: 30, offset: offset ?? 0 }, signal).then((r) => offsetPage(r, offset)));
  // a notification links to one report
  const linked = query(["reports"], () => (id ? get<Report>(`/reports/${enc(id)}`) : undefined));
  const may = $derived(session.can("reports.resolve"));
  const picked = selection(() => list.items.map((r) => r.id));
  const act = new Action();
  let shown = $state<Record<string, "blurred" | "clear">>({});

  const WORDS: Record<ReportAction, [string, string, string]> = {
    dismiss: ["Dismiss", "dismissed", ""],
    "delete-event": ["Delete the event", "resolved", "The reported event is deleted."],
    "ban-user": ["Ban the author", "resolved", "The author is banned."],
    "delete-and-ban": ["Delete and ban", "resolved", "The reported event is deleted and its author is banned."],
    "delete-media": ["Delete the file", "resolved", "The reported file is deleted."],
  };
  const KEYS = ["reports", "events", "users", "user", "media"];
  async function resolve(ids: string[], action: ReportAction, r?: Report) {
    let note: string | undefined;
    if (action !== "dismiss") {
      const who = r && action !== "delete-event" && action !== "delete-media" ? ` That is ${nameOf(r.targetPubkey, r.targetProfile)}${r.claimedPubkey ? `, not ${nameOf(r.claimedPubkey, r.claimedProfile)}, whom the report names` : ""}.` : "";
      const a = await ask({ title: r ? `${WORDS[action][0]}?` : `${WORDS[action][0]} for ${plural(ids.length, "report")}?`, text: `${WORDS[action][2]}${who} This can’t be undone from here.`, confirm: WORDS[action][0], danger: true, input: { label: "Note (optional)" } });
      if (!a) return;
      note = a.input || undefined;
    }
    if (ids.length === 1) await act.run(() => post(`/reports/${enc(ids[0])}/resolve`, { action, note }), { done: `Report ${WORDS[action][1]}`, keys: KEYS });
    else {
      const res = await act.run(() => post<{ ok: number; failed: { error: string }[] }>("/reports/bulk-resolve", { ids, action, note }), { keys: KEYS });
      if (!res) return;
      const { ok, failed } = res.value;
      toast(failed.length ? "warn" : "ok", `${plural(ok, "report")} ${WORDS[action][1]}`, { text: failed.length ? `${failed.length} failed: ${failed[0].error}` : undefined });
    }
    picked.clear();
  }
</script>

{#snippet card(r: Report, pick: boolean)}
  {const open = $derived(may && r.status === "open")}
  <article class={["item report", { on: pick && picked.has(r.id), pick: pick && picked.has(r.id) }]}>
    {#if pick && open}<input type="checkbox" checked={picked.has(r.id)} onchange={() => picked.toggle(r.id)} aria-label="Select this report" />{/if}
    <div class="grow stack">
      <div class="row wrap line">
        <span class="tag {['illegal', 'malware'].includes(r.type) ? 'bad' : 'warn'}">{r.type}</span>
        {#if r.relatedCount > 1}<span class="strong">{num(r.relatedCount)} reports about this</span>{/if}
        {#if r.targetPubkey}<User pubkey={r.targetPubkey} profile={r.targetProfile} size={24} sub="" />{:else}<span class="dim">Unknown author</span>{/if}
        <time class="dim small end" title={dateTime(r.report.created_at)}>{ago(r.report.created_at)}</time>
      </div>
      {#if r.targetEvent}
        <div class="quote stack"><span class="small dim">{kindName(r.targetEvent.kind)}, {ago(r.targetEvent.created_at)}</span><EventContent event={r.targetEvent} compact reported /></div>
      {:else if r.targetEventId}
        <p class="quote dim">Event <code>{shortHex(r.targetEventId, 6)}</code> isn’t stored any more, so who wrote it can’t be checked.</p>
      {/if}
      {#if r.targetBlob}
        {const b = $derived(r.targetBlob)}
        <div class="quote">
          {#if shown[b]}<button type="button" class="blob" aria-label={shown[b] === "clear" ? "Blur the file" : "Show the file clearly"} onclick={() => (shown[b] = shown[b] === "clear" ? "blurred" : "clear")}><img src={mediaUrl(b)} alt="Reported file" class={{ blur: shown[b] !== "clear" }} /></button>
          {:else}<button type="button" class="link" onclick={() => (shown[b] = "blurred")}>Show the reported file</button> <code class="dim small">{shortHex(b, 6)}</code>{/if}
        </div>
      {/if}
      <div class="row wrap by"><span class="dim">Reported by</span><User pubkey={r.reporter} profile={r.reporterProfile} size={20} sub="" />{#if r.report.content}<span class="any">“{r.report.content}”</span>{/if}</div>
      {#if r.claimedPubkey}
        <div class="note warn"><span>The report names {nameOf(r.claimedPubkey, r.claimedProfile)}, but {r.targetPubkey ? `${nameOf(r.targetPubkey, r.targetProfile)} posted this. A ban applies to the person who posted it.` : "several people uploaded this file. Ban them from their user pages."}</span></div>
      {/if}
      {#if r.resolution}<p class="dim">{r.status === "dismissed" ? "Dismissed" : (WORDS[r.resolution.action as ReportAction]?.[0] ?? r.resolution.action)} by {nameOf(r.resolution.by)}, {ago(r.resolution.at)}{r.resolution.note ? `: ${r.resolution.note}` : ""}</p>{/if}
      {#if open}
        <fieldset class="row wrap" disabled={act.busy}>
          <button type="button" class="btn sm" onclick={() => resolve([r.id], "dismiss", r)}>Dismiss</button>
          {#if r.targetEventId}<button type="button" class="btn sm" onclick={() => resolve([r.id], "delete-event", r)}>Delete…</button>{/if}
          {#if r.targetPubkey && r.targetEventId}<button type="button" class="btn sm danger" onclick={() => resolve([r.id], "delete-and-ban", r)}>Delete and ban…</button>
          {:else if r.targetPubkey}<button type="button" class="btn sm danger" onclick={() => resolve([r.id], "ban-user", r)}>Ban…</button>{/if}
          <Menu sm label="Other actions" items={[r.targetPubkey && r.targetEventId && { label: "Only ban the author…", danger: true, run: () => void resolve([r.id], "ban-user", r) }, r.targetBlob && { label: "Delete the file…", danger: true, run: () => void resolve([r.id], "delete-media", r) }]} />
        </fieldset>
      {/if}
    </div>
  </article>
{/snippet}

<div class="page">
  <div class="head">
    <h1>Reports</h1>
    <select class="select auto" aria-label="Type" value={type ?? ""} onchange={(e) => router.set({ type: e.currentTarget.value })}><option value="">All types</option>{#each TYPES as t}<option value={t}>{t[0].toUpperCase() + t.slice(1)}</option>{/each}</select>
  </div>
  <div class="tabs" role="tablist">
    {#each [["open", "Open"], ["resolved", "Resolved"], ["dismissed", "Dismissed"]] as [v, l]}<button role="tab" aria-selected={status === v} onclick={() => router.set({ status: v === "open" ? undefined : v })}>{l}{#if status === v && list.total !== undefined}<span class="num">{num(list.total)}</span>{/if}</button>{/each}
  </div>
  {#if id}
    <section class="stack linked">
      <div class="row"><h2 class="grow">From your notification</h2><button type="button" class="link" onclick={() => router.set({ id: undefined })}>Close</button></div>
      {#if linked.error}<Failed error={linked.error} retry={linked.reload} />{:else if linked.data}{@render card(linked.data, false)}{/if}
    </section>
  {/if}
  {#if may && status === "open" && list.items.length > 1}<label class="check"><input type="checkbox" checked={picked.all} onchange={picked.toggleAll} />Select all</label>{/if}
  <Pages {list} empty={status === "open" ? "Nothing to review" : `No ${status} reports`} text={status === "open" ? "New reports show up here by themselves." : undefined}>
    <div class="list">
      {#each list.items as r (r.id)}
        <div>
          {#if may && r.status === "open"}
            <Swipe right={{ label: "Dismiss", tone: "ok", run: () => void resolve([r.id], "dismiss", r) }} left={!!r.targetPubkey && { label: r.targetEventId ? "Delete and ban" : "Ban", tone: "bad", run: () => void resolve([r.id], r.targetEventId ? "delete-and-ban" : "ban-user", r) }}>{@render card(r, true)}</Swipe>
          {:else}{@render card(r, true)}{/if}
        </div>
      {/each}
    </div>
  </Pages>
  <SelectBar count={picked.size} clear={picked.clear} busy={act.busy}>
    <button type="button" class="btn sm" onclick={() => resolve(picked.ids, "dismiss")}>Dismiss</button>
    <button type="button" class="btn sm" onclick={() => resolve(picked.ids, "delete-event")}>Delete events…</button>
    <button type="button" class="btn sm danger" onclick={() => resolve(picked.ids, "delete-and-ban")}>Delete and ban…</button>
  </SelectBar>
</div>

<style>
  .report { display: flex; gap: 12px; align-items: flex-start; padding: 16px 0; }
  .report.pick { box-shadow: -8px 0 0 var(--beam-wash), 8px 0 0 var(--beam-wash); }
  .report > input { margin-top: 4px; }
  .line, .by { gap: 5px 10px; }
  .by { font-size: 13px; }
  .quote { gap: 5px; padding: 11px 14px; border-radius: 8px; background: var(--well); max-width: 820px; }
  .blob { padding: 0; border: 0; background: none; overflow: hidden; border-radius: 7px; }
  .blob img { max-height: 220px; }
  .blur { filter: blur(20px); }
  .linked { padding: 14px 16px 0; border-radius: 10px; box-shadow: inset 0 0 0 1.5px var(--beam); }
  fieldset { gap: 6px; }
</style>
