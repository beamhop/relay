<script lang="ts">
  import { isOwn, safeUrl } from "../lib/media";
  import { prefs, session } from "../lib/session.svelte";

  /** A picture or video named by an event. `reported`: loads only when asked, and shows blurred until clicked. */
  let { url, kind, reported = false }: { url: string; kind: "image" | "video"; reported?: boolean } = $props();
  let asked = $state(false);
  let clear = $state(false);
  let failed = $state(false);
  const src = $derived(safeUrl(url));
  const load = $derived(!!src && (asked || (!reported && (prefs.remoteMedia || isOwn(src, session.system?.publicUrl)))));
  const what = $derived(kind === "video" ? "video" : "picture");
  const reveal = (e: Event) => {
    if (!reported || clear) return;
    e.preventDefault();
    clear = true;
  };
</script>

{#if src && failed}
  <p class="dim small">This {what} from {new URL(src).host} didn’t load.</p>
{:else if src && !load}
  <button type="button" class="ask" onclick={() => (asked = true)}>Show {reported ? "reported " : ""}{what}<span class="dim small clip">from {new URL(src).host}</span></button>
{:else if src && kind === "video"}
  <!-- svelte-ignore a11y_media_has_caption -->
  <video {src} controls={!reported || clear} preload="metadata" class={{ blur: reported && !clear }} onclickcapture={reveal} onerror={() => (failed = true)}></video>
{:else if src}
  <a href={src} target="_blank" rel="noreferrer noopener" onclick={reveal}><img {src} alt="" loading="lazy" referrerpolicy="no-referrer" class={{ blur: reported && !clear }} onerror={() => (failed = true)} /></a>
{/if}

<style>
  .ask { display: grid; justify-items: start; max-width: 100%; padding: 9px 13px; border: 1px dashed var(--edge); border-radius: 7px; background: none; color: var(--sea); text-align: start; }
  .ask:hover { background: var(--well); }
  a { justify-self: start; overflow: hidden; border-radius: 7px; }
  img, video { display: block; max-height: 300px; border-radius: 7px; background: var(--well); }
  .blur { filter: blur(18px); cursor: pointer; }
</style>
