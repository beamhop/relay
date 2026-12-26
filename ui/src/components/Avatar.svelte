<script lang="ts">
  import { isOwn, safeUrl } from "../lib/media";
  import { prefs, session } from "../lib/session.svelte";
  import type { Profile } from "../lib/types";

  let { pubkey, profile, size = 32, picture }: { pubkey: string; profile?: Profile; size?: number; picture?: string } = $props();
  let failed = $state<string>();
  const src = $derived.by(() => {
    const u = safeUrl(picture ?? profile?.picture);
    return u && u !== failed && (prefs.remoteMedia || isOwn(u, session.system?.publicUrl)) ? u : undefined;
  });

  // Without a picture everyone flies a signal flag picked by their key: one of 10 patterns in two of 5 colours.
  const COLORS = ["#c4473a", "#e6ba49", "#2c6c9b", "#23333d", "#f4f1e6"];
  const PATTERNS = [
    "M0 0h12v24H0z", "M0 12h24v12H0z", "M9 0h6v9h9v6h-9v9H9v-9H0V9h9z", "M0 0h5l7 7 7-7h5v5l-7 7 7 7v5h-5l-7-7-7 7H0v-5l7-7-7-7z", "M7 7h10v10H7z",
    "M0 8h24v8H0z", "M8 0h8v24H8z", "M0 0h12v12H0zM12 12h12v12H12z", "M0 24L24 0v24z", "M12 3l9 9-9 9-9-9z",
  ];
  const flag = $derived.by(() => {
    const n = (i: number) => parseInt(pubkey.slice(i, i + 6), 16) || 0;
    const a = n(0) % 5;
    return { bg: COLORS[a], fg: COLORS[(a + 1 + (n(6) % 4)) % 5], d: PATTERNS[n(12) % 10] };
  });
</script>

{#if src}
  <img {src} alt="" width={size} height={size} loading="lazy" referrerpolicy="no-referrer" onerror={() => (failed = src)} />
{:else}
  <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true"><path fill={flag.bg} d="M0 0h24v24H0z" /><path fill={flag.fg} d={flag.d} /></svg>
{/if}

<style>
  img, svg { flex: none; border-radius: 15%; object-fit: cover; }
</style>
