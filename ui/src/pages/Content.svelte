<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Empty from "../components/Empty.svelte";
  import EventCard from "../components/EventCard.svelte";
  import Failed from "../components/Failed.svelte";
  import FilterEditor from "../components/FilterEditor.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import Menu from "../components/Menu.svelte";
  import Pages from "../components/Pages.svelte";
  import SelectBar from "../components/SelectBar.svelte";
  import Swipe from "../components/Swipe.svelte";
  import User from "../components/User.svelte";
  import { API, del, enc, failure, items, post, request } from "../lib/api";
  import { deleteEvents } from "../lib/events";
  import { ago, bytes, date, dateTime, num } from "../lib/format";
  import { emptyFilter, kindName, parseFilters, shortHex, shortNpub, parseEventId } from "../lib/nostr";
  import { router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { EventBan, EventView, Filter, ImportResult } from "../lib/types";
  import { Action, ask, message, pages, query, refresh, selection, toast } from "../lib/ui.svelte";

  const PAGE = 50;
  const can = session.can;
  const tab = $derived(router.query.get("tab") === "bans" ? "bans" : "events");
  const filters = $derived(parseFilters(router.query.get("f")));
  const none = $derived(filters.every(emptyFilter));
  const apply = (fs: Filter[]) => router.set({ f: fs.every(emptyFilter) ? undefined : JSON.stringify(fs.length === 1 ? fs[0] : fs) }, false);

  // the next page starts at the oldest second, not before it, so events that share a second aren't skipped
  const list = pages(["events"], (v: EventView) => v.event.id, async (until: number | undefined) => {
    const fs = filters.map((f) => ({ ...f, limit: Math.min(f.limit ?? PAGE, PAGE), ...(until && { until: Math.min(f.until ?? Infinity, until) }) }));
    if (tab !== "events") return { items: [] };
    const got = (await post<{ items: EventView[] }>("/events/query", { filters: fs, limit: PAGE })).items ?? [];
    const oldest = Math.min(...got.map((v) => v.event.created_at));
    const full = got.length >= PAGE && !filters.some((f) => f.limit !== undefined && f.limit < PAGE);
    return { items: got, next: full ? (oldest === until ? oldest - 1 : oldest) : undefined };
  });
  const picked = selection(() => list.items.map((v) => v.event.id));
  const act = new Action();
  const remove = (ids: string[]) => void deleteEvents(act, { ids });

  const bans = query(["bans"], () => (tab === "bans" ? items<EventBan>("/events/bans", { limit: 200 }) : undefined));

  const summary = $derived(
    filters.flatMap((f) => [
      ...(f.search ? [`“${f.search}”`] : []), ...(f.kinds ? [f.kinds.map(kindName).join(", ")] : []),
      ...(f.authors ? [f.authors.length === 1 ? `by ${shortNpub(f.authors[0])}` : `by ${f.authors.length} people`] : []),
      ...(f.ids ? [f.ids.length === 1 ? `id ${shortHex(f.ids[0], 6)}` : `${f.ids.length} ids`] : []),
      ...Object.entries(f).filter(([k]) => k[0] === "#").map(([k, v]) => `${k} ${(v as string[]).map((x) => shortHex(x, 6)).join(", ")}`),
      ...(f.since ? [`since ${date(f.since)}`] : []), ...(f.until ? [`until ${date(f.until)}`] : []),
    ]),
  );
  let editing = $state(false);

  // ------------------------------------------------------------- export and import
  let exporting = $state(false);
  async function save() {
    exporting = true;
    try {
      const blob = await (await request("GET", `/events/export?filters=${enc(JSON.stringify(filters))}`)).blob();
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = `events-${new Date().toISOString().slice(0, 16).replace(/[:T]/g, "-")}.jsonl`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(a.href), 10_000);
      toast("ok", `Exported ${bytes(blob.size)}`);
    } catch (e) {
      toast("bad", "The export failed", { text: message(e) });
    }
    exporting = false;
  }
  let importing = $state(false);
  let file = $state.raw<File>();
  let bypass = $state(false);
  let progress = $state<number | null>(null);
  let result = $state.raw<ImportResult>();
  let problem = $state("");
  let xhr: XMLHttpRequest | undefined;
  function upload() {
    if (!file || progress !== null) return;
    [progress, problem] = [0, ""];
    // fetch can't report how much has been sent
    const x = (xhr = new XMLHttpRequest());
    x.open("POST", `${API}/events/import${bypass ? "?bypassPolicies=true" : ""}`);
    x.setRequestHeader("X-Requested-With", "beamhop");
    x.setRequestHeader("Content-Type", "application/x-ndjson");
    x.upload.onprogress = (e) => e.lengthComputable && (progress = e.loaded / e.total);
    x.onload = () => {
      progress = null;
      if (x.status >= 200 && x.status < 300) {
        result = JSON.parse(x.responseText) as ImportResult;
        refresh("events");
      } else problem = failure(x.status, x.responseText, "/events/import").message;
    };
    x.onerror = () => ([progress, problem] = [null, "The connection was lost during the upload."]);
    x.send(file);
  }
  const closeImport = () => {
    if (progress !== null) xhr?.abort();
    [importing, file, progress, result, problem, bypass] = [false, undefined, null, undefined, "", false];
  };
  async function banId() {
    const a = await ask({ title: "Ban an event id", text: "Deletes the event if it’s stored, and refuses it from now on.", confirm: "Ban", danger: true, input: { label: "Event id", placeholder: "note1…, nevent1… or hex", required: true } });
    if (!a) return;
    const id = parseEventId(a.input);
    if (!id) return toast("bad", "That isn’t an event id");
    await act.run(() => post("/events/bans", { id }), { done: "Event banned", keys: ["bans", "events"] });
  }
</script>

<div class="page">
  <div class="head">
    <h1>Events</h1>
    <div class="row">
      {#if can("content.export")}<button type="button" class="btn" disabled={exporting} onclick={save}><Icon name="download" />{exporting ? "Exporting…" : "Export"}</button>{/if}
      {#if can("content.import")}<button type="button" class="btn" onclick={() => (importing = true)}><Icon name="upload" />Import</button>{/if}
    </div>
  </div>
  <div class="tabs" role="tablist">
    <button role="tab" aria-selected={tab === "events"} onclick={() => router.set({ tab: undefined })}>Stored events</button>
    <button role="tab" aria-selected={tab === "bans"} onclick={() => router.set({ tab: "bans" })}>Banned event ids</button>
  </div>

  {#if tab === "bans"}
    <div class="row wrap"><p class="dim grow">Events with these ids are refused if someone publishes them again. Lifting a ban doesn’t bring the event back.</p>{#if can("content.delete")}<button type="button" class="btn sm" disabled={act.busy} onclick={banId}>Ban an id…</button>{/if}</div>
    {#if bans.error}<Failed error={bans.error} retry={bans.reload} />
    {:else if !bans.data}<Loading />
    {:else if !bans.data.length}<Empty title="No banned event ids" />
    {:else}
      <ul class="list">
        {#each bans.data as b (b.id)}
          <li class="item row wrap ban">
            <div class="grow"><code class="any">{b.id}</code><p class="dim">{b.reason || "No reason"}</p></div>
            <span class="small dim" title={dateTime(b.at)}>{ago(b.at)}</span><User pubkey={b.by} size={22} />
            {#if can("content.delete")}<button type="button" class="btn sm" disabled={act.busy} onclick={() => act.run(() => del(`/events/bans/${enc(b.id)}`), { done: "Ban lifted", keys: ["bans"] })}>Lift ban</button>{/if}
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    <div class="split">
      <div class="side"><FilterEditor {filters} {apply} /></div>
      <div class="stack">
        <div class="row wrap">
          <button type="button" class="btn phone" onclick={() => (editing = true)}><Icon name="filter" />Filter</button>
          {#if can("content.delete") && list.items.length}<label class="check"><input type="checkbox" checked={picked.all} onchange={picked.toggleAll} />Select all</label>{/if}
          <p class="grow dim any">{none ? "All events, newest first" : summary.join("; ")}</p>
          {#if !none}<button type="button" class="link" onclick={() => apply([{}])}>Clear filter</button>{/if}
          {#if !none && can("content.delete")}<Menu sm label="Actions for all matches" items={[{ label: "Delete all matches…", danger: true, run: () => void deleteEvents(act, { filters }) }]} />{/if}
        </div>
        <Pages {list} empty="No events match" text={none ? "Nothing is stored yet." : "Try a wider filter."}>
          <div class="list">
            {#each list.items as v (v.event.id)}
              <div>
                <Swipe left={can("content.delete") && { label: "Delete", tone: "bad", run: () => remove([v.event.id]) }}>
                  <EventCard event={v.event} author={v.author} reports={v.reports} picked={picked.has(v.event.id)} onpick={can("content.delete") ? () => picked.toggle(v.event.id) : undefined} ondelete={can("content.delete") ? () => remove([v.event.id]) : undefined} />
                </Swipe>
              </div>
            {/each}
          </div>
        </Pages>
        <SelectBar count={picked.size} clear={picked.clear} busy={act.busy}><button type="button" class="btn sm danger" onclick={() => remove(picked.ids)}>Delete…</button></SelectBar>
      </div>
    </div>
  {/if}
</div>

{#if editing}
  <Dialog title="Filter events" onclose={() => (editing = false)}><FilterEditor {filters} apply={(f) => { void apply(f); editing = false; }} /></Dialog>
{/if}
{#if importing}
  <Dialog title={result ? "Import finished" : "Import events"} text={result ? undefined : "A JSONL file, with one signed event on each line."} onclose={closeImport} onsubmit={result ? closeImport : upload}>
    {#if result}
      <dl class="facts"><dt>Imported</dt><dd class="num strong">{num(result.imported)}</dd><dt>Already stored</dt><dd class="num">{num(result.duplicates)}</dd><dt>Refused</dt><dd class={["num", { bad: result.rejected }]}>{num(result.rejected)}</dd></dl>
      {#if result.errors.length}<pre class="note small errors">{result.errors.slice(0, 200).join("\n")}</pre>{/if}
    {:else}
      <div class="field"><label for="file">File</label><input id="file" class="input" type="file" accept=".jsonl,.ndjson,.json,.txt" disabled={progress !== null} onchange={(e) => (file = e.currentTarget.files?.[0])} /></div>
      <label class="check"><input type="checkbox" bind:checked={bypass} disabled={progress !== null} /><span>Skip the relay’s rules<br /><span class="hint">Accepts events that access or moderation settings would refuse. Signatures are always checked.</span></span></label>
      {#if progress !== null}<progress value={progress} aria-label="Upload progress"></progress><p class="dim small" role="status">{progress < 1 ? `Uploading, ${Math.round(progress * 100)}%` : "Storing events…"}</p>{/if}
      {#if problem}<p class="note bad" role="alert">{problem}</p>{/if}
    {/if}
    {#snippet actions()}
      {#if result}<button class="btn main">Done</button>{:else}<button class="btn main" disabled={!file || progress !== null}>Import{file ? ` ${bytes(file.size)}` : ""}</button>{/if}
    {/snippet}
  </Dialog>
{/if}

<style>
  .split { display: grid; grid-template-columns: 270px minmax(0, 1fr); gap: 36px; align-items: start; }
  .side { position: sticky; top: 24px; }
  .phone { display: none; }
  .errors { max-height: 240px; overflow: auto; }
  progress { width: 100%; accent-color: var(--data); }
  .ban { gap: 6px 16px; }
  @media (max-width: 1000px) { .split { grid-template-columns: 1fr; } .side { display: none; } .phone { display: inline-flex; } }
</style>
