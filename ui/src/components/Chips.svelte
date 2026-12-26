<script lang="ts" generics="T extends string | number">
  import Icon from "./Icon.svelte";
  /** A list of values typed one at a time (Enter or comma), or pasted several at once. */
  let { value = $bindable(), id, label, numeric = false, placeholder = "", parse, show = String, disabled = false }: {
    value: T[]; id?: string; label?: string; numeric?: boolean; placeholder?: string;
    /** the value to store, or undefined when what was typed isn't valid */
    parse?: (s: string) => T | undefined; show?: (v: T) => string; disabled?: boolean;
  } = $props();
  let draft = $state("");
  let bad = $state("");
  let input: HTMLInputElement;
  const read = (s: string): T | undefined => (parse ? parse(s) : numeric ? (/^\d{1,5}$/.test(s) && Number(s) <= 65535 ? (Number(s) as T) : undefined) : (s as T));

  function commit() {
    const next = [...value];
    const wrong: string[] = [];
    for (const s of draft.split(/[\s,]+/).filter(Boolean)) {
      const v = read(s);
      if (v === undefined) wrong.push(s);
      else if (!next.includes(v)) next.push(v);
    }
    if (next.length !== value.length) value = next;
    draft = wrong.join(" ");
    bad = wrong.length ? `${wrong.length > 1 ? "These aren’t" : "This isn’t"} valid here` : "";
  }
  const remove = (v: T) => (value = value.filter((x) => x !== v));
</script>

<div class={["chips input", { off: disabled }]}>
  {#each value as v (v)}
    <span class="chip">{show(v)}{#if !disabled}<button type="button" aria-label="Remove {show(v)}" onclick={() => { remove(v); input.focus(); }}><Icon name="close" size={13} /></button>{/if}</span>
  {/each}
  <input
    bind:this={input} {id} {disabled} aria-label={label} aria-invalid={!!bad} inputmode={numeric ? "numeric" : undefined} autocapitalize="off" autocomplete="off" spellcheck="false"
    placeholder={value.length ? "" : placeholder} bind:value={draft}
    oninput={() => { bad = ""; if (/[,\s]$/.test(draft)) commit(); }}
    onblur={commit}
    onkeydown={(e) => {
      if (e.key === "Enter" && draft.trim()) { e.preventDefault(); commit(); }
      if (e.key === "Backspace" && !draft && value.length) remove(value[value.length - 1]);
    }}
  />
</div>
{#if bad}<p class="hint bad" role="alert">{bad}</p>{/if}

<style>
  .chips { display: flex; flex-wrap: wrap; gap: 4px; padding: 4px; height: auto; }
  .off { background: var(--well); }
  .chip { display: inline-flex; align-items: center; gap: 2px; max-width: 100%; padding: 2px 4px 2px 8px; border-radius: 4px; background: var(--well); font-size: 13px; overflow-wrap: anywhere; }
  .off .chip { padding-inline-end: 8px; background: var(--sheet); }
  .chip button { display: grid; place-items: center; width: 22px; height: 22px; border: 0; background: none; color: var(--dim); border-radius: 4px; }
  .chip button:hover { color: var(--ink); }
  input { flex: 1; min-width: 48px; border: 0; background: none; outline: none; padding: 2px 6px; min-height: 26px; }
  input::placeholder { color: var(--dim); opacity: .85; }
</style>
