<script lang="ts">
  import { session } from "../lib/session.svelte";
  /** What an agent may do; nothing is chosen beforehand. */
  let { access = $bindable(), sensitive = $bindable() }: { access: "read" | "write" | null; sensitive: boolean } = $props();
  const owner = $derived(session.can("admins.manage"));
  const some = $derived(owner || session.can("plugins.manage"));
  const uid = $props.id();
</script>

<fieldset class="stack">
  <legend class="label">What it may do</legend>
  <label class="check"><input type="radio" name={uid} checked={access === "read"} onchange={() => { access = "read"; sensitive = false; }} /><span>Read only<br /><span class="hint">Look at everything you can see, change nothing.</span></span></label>
  <label class="check"><input type="radio" name={uid} checked={access === "write"} onchange={() => (access = "write")} /><span>Full access<br /><span class="hint">Also change, ban and delete, as far as your role allows.</span></span></label>
  {#if some}
    <label class="check sub"><input type="checkbox" disabled={access !== "write"} bind:checked={sensitive} /><span>And sensitive actions<br /><span class="hint">{owner ? "Change roles, storage and the metrics token, make backups and install plugins." : "Install plugins."}</span></span></label>
  {/if}
</fieldset>

<style>
  legend { margin-bottom: 8px; }
  .sub { margin-inline-start: 26px; }
</style>
