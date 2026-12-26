<script lang="ts">
  import { asking, reply, type Question } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";

  let { q }: { q: Question } = $props();
  const id = $props.id();
  let input = $state("");
  // svelte-ignore state_referenced_locally
  let options = $state<Record<string, boolean>>(Object.fromEntries((q.options ?? []).map((o) => [o.key, !!o.on])));
  const ready = $derived(q.input?.mustBe ? input.trim() === q.input.mustBe : !q.input?.required || !!input.trim());
  const send = () => asking.q && ready && reply({ input: q.input?.type === "password" ? input : input.trim(), options: { ...options } });
</script>

<Dialog title={q.title} text={q.text} onclose={() => reply(null)} onsubmit={send} children={q.code || q.input || q.options ? body : undefined}>
  {#snippet actions()}
    <button type="button" class="btn" data-focus={q.input ? undefined : true} onclick={() => reply(null)}>Cancel</button>
    <button class={["btn main", { danger: q.danger }]} disabled={!ready}>{q.confirm}</button>
  {/snippet}
</Dialog>

{#snippet body()}
  {#if q.code}<pre class="note mono small">{q.code}</pre>{/if}
  {#each q.options ?? [] as o (o.key)}
    <label class="check"><input type="checkbox" bind:checked={options[o.key]} />{o.label}</label>
  {/each}
  {#if q.input}
    <div class="field">
      <label for={id}>{q.input.label}</label>
      <input {id} class="input" data-focus type={q.input.type ?? "text"} autocomplete={q.input.type === "password" ? "current-password" : "off"} placeholder={q.input.placeholder} bind:value={input} />
    </div>
  {/if}
{/snippet}
