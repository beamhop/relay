<script lang="ts">
  import { message } from "../lib/ui.svelte";
  let { error, retry }: { error: unknown; retry: () => void } = $props();
</script>

<div class="note bad" role="alert"><span class="grow">{message(error)}</span><button type="button" class="link" onclick={retry}>Try again</button></div>
