<script lang="ts">
  import { bytes, num, plural } from "../lib/format";
  import { linkify, mediaKind } from "../lib/media";
  import { kindName, nameOf, parseProfile, shortHex, tag, tagCount } from "../lib/nostr";
  import type { NostrEvent } from "../lib/types";
  import Avatar from "./Avatar.svelte";
  import Remote from "./Remote.svelte";

  let { event, compact = false, reported = false }: { event: NostrEvent; compact?: boolean; reported?: boolean } = $props();
  let whole = $state(false);
  const k = $derived(event.kind);
  const p = $derived(k === 0 ? parseProfile(event.content) : undefined);
  const title = $derived(tag(event, "title") ?? tag(event, "name") ?? (k >= 30000 ? tag(event, "d") : undefined));
  const text = $derived.by(() => {
    if (k === 6 || k === 16) {
      try {
        const inner = JSON.parse(event.content) as NostrEvent;
        return typeof inner.content === "string" ? inner.content : "";
      } catch {
        return "";
      }
    }
    if (k >= 30023 && k <= 30024) return tag(event, "summary") || event.content;
    if (k === 7) return "";
    return event.content;
  });
  const parts = $derived(linkify(text, whole ? Infinity : compact ? 280 : 900));
  const media = $derived.by(() => {
    const urls = linkify(text).parts.flatMap((x) => ("url" in x && mediaKind(x.url) ? [x.url] : []));
    for (const t of event.tags) {
      if (t[0] === "imeta") urls.push(...t.slice(1).filter((x) => x.startsWith("url ")).map((x) => x.slice(4)));
      if (k >= 30000 && t[0] === "image" && t[1]) urls.push(t[1]);
    }
    return [...new Set(urls)].slice(0, 4);
  });
  const reportOf = $derived(event.tags.find((t) => t[0] === "e") ?? event.tags.find((t) => t[0] === "x") ?? event.tags.find((t) => t[0] === "p"));
  const counts = $derived([...event.tags.reduce((m, t) => m.set(t[0], (m.get(t[0]) ?? 0) + 1), new Map<string, number>())].slice(0, 8));
  const mention = (s: string) => s.replace(/nostr:(npub|nprofile|note|nevent|naddr)1[02-9ac-hj-np-z]+/g, (m) => `${m.slice(6, 18)}…`);
</script>

<svelte:boundary>
  {#if p}
    <div class="row top">
      <Avatar pubkey={event.pubkey} profile={reported ? undefined : p} size={40} />
      <div class="any"><p class="strong">{nameOf(event.pubkey, p)}</p>{#if p.nip05}<p class="dim small">{p.nip05}</p>{/if}{#if p.about}<p class="text">{p.about.slice(0, 400)}</p>{/if}</div>
    </div>
  {:else if k === 3}
    <p>Follows {plural(tagCount(event, "p"), "account")}</p>
  {:else if k === 5}
    <p class="any">Asks to delete {plural(tagCount(event, "e") + tagCount(event, "a"), "event")}{event.content ? `: ${event.content}` : ""}</p>
  {:else if k === 7}
    <p class="any">{event.content === "+" || !event.content ? "Liked" : event.content === "-" ? "Disliked" : `Reacted ${event.content.slice(0, 40)} to`} <code>{shortHex(tag(event, "e"), 6)}</code></p>
  {:else if k === 1984}
    <p class="any">Reported {reportOf?.[0] === "p" ? "user" : reportOf?.[0] === "x" ? "file" : "event"} <code>{shortHex(reportOf?.[1], 6)}</code> for {reportOf?.[2] || "other"}{event.content ? `: ${event.content}` : ""}</p>
  {:else if k === 9735}
    <p>Zap{tag(event, "amount") ? ` of ${num(Number(tag(event, "amount")) / 1000)} sats` : ""}</p>
  {:else if [4, 13, 1059, 21059].includes(k)}
    <p class="dim">Encrypted, {bytes(event.content.length)}</p>
  {:else}
    <div class="stack body">
      {#if k === 6 || k === 16}<p class="dim">Reposted <code>{shortHex(tag(event, "e"), 6)}</code></p>{/if}
      {#if title}<p class="strong any">{title}</p>{/if}
      {#if text}
        <p class="text any">{#each parts.parts as x}{#if "url" in x}<a href={x.url} target="_blank" rel="noreferrer noopener">{x.url.length > 60 ? `${x.url.slice(0, 57)}…` : x.url}</a>{:else}{mention(x.text)}{/if}{/each}{#if parts.cut}…{/if}</p>
        {#if parts.cut || whole}<button type="button" class="link small" onclick={() => (whole = !whole)}>{whole ? "Show less" : "Show all"}</button>{/if}
      {:else if !media.length && !title && k !== 6}
        <p class="dim">{kindName(k)} without text{#if counts.length}, tags: {counts.map(([t, n]) => (n > 1 ? `${t} ×${n}` : t)).join(", ")}{/if}</p>
      {/if}
      {#each media as url (url)}<Remote {url} kind={mediaKind(url) ?? "image"} {reported} />{/each}
    </div>
  {/if}
  {#snippet failed()}<p class="bad">This event can’t be shown.</p>{/snippet}
</svelte:boundary>

<style>
  .body { gap: 7px; justify-items: start; }
  .text { white-space: pre-wrap; max-width: 76ch; }
</style>
