<script lang="ts">
  import { ago, dateTime, plural } from "../lib/format";
  import { kindLabel, nevent, shortHex } from "../lib/nostr";
  import type { NostrEvent, Profile } from "../lib/types";
  import { copy } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import EventContent from "./EventContent.svelte";
  import Menu from "./Menu.svelte";
  import User from "./User.svelte";

  let { event, author, reports = 0, picked, onpick, ondelete, compact = false }: {
    event: NostrEvent; author?: Profile; reports?: number; picked?: boolean; onpick?: () => void; ondelete?: () => void; compact?: boolean;
  } = $props();
  let raw = $state(false);
</script>

<article class={["item event", { on: picked, pick: picked }]}>
  {#if onpick}<input type="checkbox" checked={picked} onchange={onpick} aria-label="Select this event" />{/if}
  <div class="grow stack">
    <div class="row wrap meta">
      {#if !compact}<User pubkey={event.pubkey} profile={author} size={26} sub="" />{/if}
      <span class="tag">{kindLabel(event.kind)}</span>
      {#if reports}<span class="tag bad">{plural(reports, "report")}</span>{/if}
      <time class="dim small" title={dateTime(event.created_at)}>{ago(event.created_at)}</time>
    </div>
    <EventContent {event} {compact} />
  </div>
  <Menu
    sm
    label="Event actions"
    items={[
      { label: "Show JSON", run: () => (raw = true) },
      { label: "Copy event id", run: () => copy(event.id, "Event id copied") },
      { label: "Copy nevent", run: () => copy(nevent(event), "nevent copied") },
      ondelete && "line",
      ondelete && { label: "Delete event…", danger: true, run: ondelete },
    ]}
  />
</article>
{#if raw}
  <Dialog wide title="Event {shortHex(event.id, 6)}" onclose={() => (raw = false)}>
    <pre class="note">{JSON.stringify(event, null, 2)}</pre>
    {#snippet actions()}<button type="button" class="btn" onclick={() => copy(JSON.stringify(event), "JSON copied")}>Copy JSON</button>{/snippet}
  </Dialog>
{/if}

<style>
  .event { display: flex; gap: 11px; align-items: flex-start; padding: 13px 0; }
  .event.pick { box-shadow: -8px 0 0 var(--beam-wash), 8px 0 0 var(--beam-wash); }
  .stack { gap: 7px; }
  .meta { gap: 4px 10px; min-height: 30px; }
  input { margin-top: 6px; }
</style>
