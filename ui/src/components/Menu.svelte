<script module lang="ts">
  export type MenuItem = { label: string; run?: () => void; href?: string; external?: boolean; danger?: boolean } | false | null | undefined | "" | "line";
</script>

<script lang="ts">
  import Icon, { type IconName } from "./Icon.svelte";

  let { items, label = "More actions", text, icon = "more", sm = false }: { items: MenuItem[]; label?: string; text?: string; icon?: IconName; sm?: boolean } = $props();
  let open = $state(false);
  let button = $state<HTMLButtonElement>()!;
  let menu = $state<HTMLElement>();
  const shown = $derived(items.filter((i) => i && i !== "line"));

  function place(m: HTMLElement) {
    m.showPopover();
    const b = button.getBoundingClientRect();
    const down = b.bottom + m.offsetHeight + 8 < innerHeight || b.top < m.offsetHeight + 8;
    m.style.top = `${Math.max(8, down ? b.bottom + 4 : b.top - m.offsetHeight - 4)}px`;
    m.style.left = `${Math.max(8, Math.min(b.right - m.offsetWidth, innerWidth - m.offsetWidth - 8))}px`;
    m.querySelector<HTMLElement>("[role=menuitem]")?.focus();
    const away = (e: Event) => !m.contains(e.target as Node) && !button.contains(e.target as Node) && (open = false);
    addEventListener("pointerdown", away, true);
    addEventListener("scroll", away, true);
    return () => {
      removeEventListener("pointerdown", away, true);
      removeEventListener("scroll", away, true);
    };
  }
  function close() {
    open = false;
    button.focus();
  }
  function keys(e: KeyboardEvent) {
    const all = [...menu!.querySelectorAll<HTMLElement>("[role=menuitem]")];
    const at = all.indexOf(document.activeElement as HTMLElement);
    const go = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: -1 }[e.key];
    if (go !== undefined) all.at(go % all.length)?.focus();
    else if (e.key === "Escape") close();
    else if (e.key === "Tab") return void (open = false);
    else return;
    e.preventDefault();
    e.stopPropagation();
  }
</script>

{#if shown.length}
  <button bind:this={button} type="button" class={[`btn ${text ? '' : 'plain icon'}`, { sm }]} aria-haspopup="menu" aria-expanded={open} aria-label={text ? undefined : label} onclick={() => (open = !open)}>
    <Icon name={icon} />{text ?? ""}
  </button>
{/if}
{#if open}
  <div bind:this={menu} {@attach place} popover="manual" role="menu" tabindex="-1" aria-label={label} onkeydown={keys}>
    {#each items as i}
      {#if i === "line"}
        <hr />
      {:else if i}
        {#if i.href}
          <a role="menuitem" tabindex="-1" href={i.href} target={i.external ? "_blank" : undefined} rel="noreferrer noopener" onclick={() => (open = false)}>{i.label}</a>
        {:else}
          <button type="button" role="menuitem" tabindex="-1" class={{ danger: i.danger }} onclick={() => { close(); i.run?.(); }}>{i.label}</button>
        {/if}
      {/if}
    {/each}
  </div>
{/if}

<style>
  [role="menu"] { position: fixed; margin: 0; padding: 5px; min-width: 180px; max-width: calc(100vw - 16px); max-height: calc(100dvh - 16px); overflow: auto; border: 1px solid var(--line); border-radius: 9px; background: var(--sheet); color: var(--ink); box-shadow: 0 10px 30px rgb(8 24 34 / .2); }
  a, [role="menuitem"] { display: block; width: 100%; padding: 7px 10px; border: 0; border-radius: 5px; background: none; color: inherit; text-align: start; text-decoration: none; }
  [role="menuitem"]:hover, [role="menuitem"]:focus { background: var(--well); outline: none; }
  [role="menuitem"]:focus-visible { outline: 2px solid var(--beam); outline-offset: -2px; }
  .danger { color: var(--bad) !important; }
  hr { margin: 5px 0; border: 0; border-top: 1px solid var(--line); }
  hr:first-child, hr:last-child, hr + hr { display: none; }
  @media (max-width: 760px) { [role="menuitem"] { padding: 11px 12px; } }
</style>
