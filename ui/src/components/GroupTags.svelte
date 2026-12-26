<script lang="ts">
  import type { Group } from "../lib/types";
  let { g }: { g: Group } = $props();
</script>

{#if g.private}<span class="tag" title="Only members can read">Private</span>{/if}
{#if g.closed}<span class="tag" title="Requests to join aren’t accepted automatically">Closed</span>{/if}
{#if g.restricted}<span class="tag" title="Only members can write">Members write</span>{/if}
{#if g.hidden}<span class="tag" title="Not shown to people outside the group">Hidden</span>{/if}
