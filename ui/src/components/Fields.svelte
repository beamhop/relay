<script lang="ts">
  import { bytes } from "../lib/format";
  import type { Field, Values } from "../lib/fields";
  import { kindLabel, parsePubkey, shortNpub } from "../lib/nostr";
  import Chips from "./Chips.svelte";
  import Self from "./Fields.svelte";

  let { fields, values = $bindable(), disabled = false }: { fields: Field[]; values: Values; disabled?: boolean } = $props();
  const uid = $props.id();
  const get = (f: Field) => values[f.key] ?? f.fallback;
  function set(f: Field, v: unknown) {
    const next = { ...values };
    if (v === undefined) delete next[f.key];
    else next[f.key] = v;
    values = next;
  }
  const nothing = (f: Field) => ("empty" in f ? f.empty : undefined);
  const number = (f: Field, s: string, unit = 1) => set(f, s === "" ? nothing(f) : Math.round(Number(s) * unit * 1e6) / 1e6);

  const UNITS = [["KB", 1024], ["MB", 1024 ** 2], ["GB", 1024 ** 3]] as const;
  // the unit stays as chosen while typing
  const units = $state<Record<string, number>>({});
  const unit = (f: Field) => units[f.key] ?? [...UNITS].reverse().find(([, n]) => Number(get(f)) >= n)?.[1] ?? 1024 ** 2;
  const wide = (f: Field) => ["long", "radio", "switch", "group", "json", "checks"].includes(f.type);

  let bad = $state<Record<string, string>>({});
  function json(f: Field, el: HTMLTextAreaElement) {
    try {
      set(f, el.value.trim() ? JSON.parse(el.value) : nothing(f));
      bad[f.key] = "";
    } catch (e) {
      bad[f.key] = (e as Error).message;
    }
    el.setCustomValidity(bad[f.key] && "This isn’t valid JSON");
  }
  function pubkey(f: Field, el: HTMLInputElement) {
    const pk = parsePubkey(el.value);
    el.setCustomValidity(el.value.trim() && !pk ? "Enter an npub or a 64-character hex key" : "");
    set(f, pk ?? el.value.trim());
  }
</script>

<div class="fields">
  {#each fields as f (f.key)}
    {const id = $derived(`${uid}-${f.key}`)}
    {const hint = $derived(f.hint ? `${id}-h` : undefined)}
    <div class={["field", { wide: wide(f) }]}>
      {#if f.type === "switch"}
        <label class="toggle" for={id}>
          <span><span class="label">{f.label}</span>{#if f.hint}<span class="hint" id={hint}><br />{f.hint}</span>{/if}</span>
          <input {id} class="switch" type="checkbox" role="switch" {disabled} aria-describedby={hint} checked={!!get(f)} onchange={(e) => set(f, e.currentTarget.checked)} />
        </label>
      {:else if f.type === "radio" || f.type === "checks" || f.type === "group"}
        <fieldset class={["stack", { group: f.type === "group" }]} {disabled}>
          <legend class="label">{f.label}</legend>
          {#if f.hint}<p class="hint">{f.hint}</p>{/if}
          {#if f.type === "group"}
            <Self fields={f.fields!} {disabled} bind:values={() => (get(f) ?? {}) as Values, (v) => set(f, v)} />
          {:else}
            {#each f.options! as o (o.value)}
              <label class="check">
                {#if f.type === "radio"}
                  <input type="radio" name={id} checked={get(f) === o.value} onchange={() => set(f, o.value)} />
                {:else}
                  {const list = $derived((get(f) ?? []) as unknown[])}
                  <input type="checkbox" checked={list.includes(o.value)} onchange={(e) => set(f, e.currentTarget.checked ? [...list, o.value] : list.filter((x) => x !== o.value))} />
                {/if}
                <span>{o.label}{#if o.hint}<span class="hint"><br />{o.hint}</span>{/if}</span>
              </label>
            {/each}
          {/if}
        </fieldset>
      {:else}
        <label for={id}>{f.label}</label>
        {#if f.type === "long"}
          <textarea {id} class="area" rows="3" {disabled} aria-describedby={hint} placeholder={f.placeholder} value={get(f) ?? ""} oninput={(e) => set(f, e.currentTarget.value || ("empty" in f ? f.empty : ""))}></textarea>
        {:else if f.type === "json"}
          <textarea {id} class="area mono" rows="5" spellcheck="false" {disabled} aria-describedby={hint} aria-invalid={!!bad[f.key]} value={get(f) === undefined ? "" : JSON.stringify(get(f), null, 2)} onchange={(e) => json(f, e.currentTarget)}></textarea>
          {#if bad[f.key]}<p class="hint bad">{bad[f.key]}</p>{/if}
        {:else if f.type === "select"}
          <select {id} class="select" {disabled} aria-describedby={hint} value={String(get(f) ?? "")} onchange={(e) => set(f, f.options!.find((o) => String(o.value) === e.currentTarget.value)?.value ?? nothing(f))}>
            {#if f.optional || get(f) === undefined}<option value="">{f.optional ? "Not set" : "Choose…"}</option>{/if}
            {#each f.options! as o (o.value)}<option value={String(o.value)}>{o.label}</option>{/each}
          </select>
        {:else if f.type === "number"}
          <div class="unit">
            <input {id} class="input" type="number" inputmode="decimal" step={f.step ?? 1} min={f.min} max={f.max} required={!f.optional} {disabled} aria-describedby={hint} placeholder={f.placeholder ?? (f.fallback === undefined ? "" : String(f.fallback))} value={values[f.key] ?? ""} oninput={(e) => !e.currentTarget.validity.badInput && number(f, e.currentTarget.value)} />
            {#if f.unit}<span class="dim">{f.unit}</span>{/if}
          </div>
        {:else if f.type === "bytes"}
          <div class="unit">
            <input {id} class="input" type="number" inputmode="decimal" step="any" min={f.min ?? 0} required {disabled} aria-describedby={hint} value={get(f) === undefined ? "" : Math.round((Number(get(f)) / unit(f)) * 100) / 100} title={bytes(Number(get(f)))} onchange={(e) => set(f, Math.round(Number(e.currentTarget.value) * unit(f)))} />
            <select class="select auto" aria-label="Unit for {f.label}" {disabled} value={unit(f)} onchange={(e) => { const shown = Number(get(f)) / unit(f); units[f.key] = Number(e.currentTarget.value); set(f, Math.round(shown * units[f.key])); }}>
              {#each UNITS as [name, n]}<option value={n}>{name}</option>{/each}
            </select>
          </div>
        {:else if f.type === "kinds" || f.type === "numbers"}
          <Chips {id} {disabled} numeric={f.type === "kinds"} parse={f.type === "numbers" ? (s: string) => (Number.isFinite(Number(s)) ? Number(s) : undefined) : undefined} placeholder={f.placeholder} show={f.type === "kinds" ? kindLabel : String} bind:value={() => (get(f) ?? []) as number[], (v) => set(f, v.length || !("empty" in f) ? v : f.empty)} />
        {:else if f.type === "pubkeys"}
          <Chips {id} {disabled} parse={parsePubkey} placeholder="npub or hex" show={shortNpub} bind:value={() => (get(f) ?? []) as string[], (v) => set(f, v)} />
        {:else if f.type === "list"}
          <Chips {id} {disabled} parse={(s: string) => (!f.pattern || f.pattern.test(s) ? s : undefined)} placeholder={f.placeholder} bind:value={() => (get(f) ?? []) as string[], (v) => set(f, v)} />
        {:else if f.type === "pubkey"}
          <input {id} class="input" {disabled} aria-describedby={hint} autocapitalize="off" autocomplete="off" spellcheck="false" placeholder="npub or hex" value={get(f) ?? ""} onchange={(e) => pubkey(f, e.currentTarget)} />
        {:else}
          <input {id} class="input" type={f.type === "secret" ? "password" : f.type === "url" ? "url" : "text"} autocomplete={f.type === "secret" ? "new-password" : "off"} {disabled} aria-describedby={hint} placeholder={f.placeholder ?? (f.fallback === undefined ? "" : String(f.fallback))} value={values[f.key] ?? ""} oninput={(e) => set(f, e.currentTarget.value || ("empty" in f ? f.empty : f.fallback !== undefined ? undefined : ""))} />
        {/if}
        {#if f.hint}<p class="hint" id={hint}>{f.hint}</p>{/if}
      {/if}
    </div>
  {/each}
</div>

<style>
  .wide { grid-column: 1 / -1; max-width: 68ch; }
  .unit { display: flex; align-items: center; gap: 8px; }
  .unit .input { flex: 1; min-width: 80px; }
  .group { padding: 14px; border-radius: 9px; background: var(--well); }
  .group > legend { float: inline-start; }
  legend { margin-bottom: 8px; }
</style>
