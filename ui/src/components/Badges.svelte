<script lang="ts">
  import { roleName } from "../lib/people";
  import type { User } from "../lib/types";
  let { u }: { u: Pick<User, "status" | "role" | "allowed" | "denied"> } = $props();
</script>

<span class="row wrap">
  {#if u.status === "banned"}<span class="tag bad">Banned</span>{:else if u.status === "muted"}<span class="tag warn">Muted</span>{/if}
  {#if u.role}<span class="tag sea">{roleName(u.role)}</span>{/if}
  {#if u.allowed}<span class="tag ok">Allowed</span>{/if}
  {#if u.denied}<span class="tag bad">Denied</span>{/if}
</span>

<style>
  span.row { display: inline-flex; gap: 4px; }
</style>
