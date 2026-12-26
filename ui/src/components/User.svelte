<script lang="ts">
  import { nameOf, npub, profileName, shortNpub } from "../lib/nostr";
  import { session } from "../lib/session.svelte";
  import { href } from "../lib/router.svelte";
  import type { Profile } from "../lib/types";
  import Avatar from "./Avatar.svelte";

  /** `sub`: a second line instead of the npub; "" for none */
  let { pubkey, profile, size = 32, sub, link = true }: { pubkey: string; profile?: Profile; size?: number; sub?: string; link?: boolean } = $props();
  const second = $derived(sub ?? (profileName(profile) ? shortNpub(pubkey) : ""));
  const tag = $derived(link && session.can("users.view") ? "a" : "span");
</script>

<svelte:element this={tag} class="user" href={tag === "a" ? href(`/users/${pubkey}`) : undefined} title={npub(pubkey)}>
  <Avatar {pubkey} {profile} {size} />
  <span class="text">
    <span class="clip name">{nameOf(pubkey, profile)}</span>
    {#if second}<span class="clip dim small">{second}</span>{/if}
  </span>
</svelte:element>

<style>
  .user { display: inline-flex; align-items: center; gap: 9px; min-width: 0; max-width: 100%; color: inherit; text-decoration: none; vertical-align: middle; }
  .text { display: grid; min-width: 0; line-height: 1.35; }
  .name { font-weight: 700; }
  a.user:hover .name { text-decoration: underline; }
</style>
