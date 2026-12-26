<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";

  let { title, text, onclose, wide = false, children, actions, onsubmit }: {
    title: string; text?: string; onclose: () => void; wide?: boolean; children?: Snippet; actions?: Snippet; onsubmit?: () => void;
  } = $props();
  const id = $props.id();
  // a native modal dialog: the browser traps focus, makes the page behind inert and gives focus back
  const open = (d: HTMLDialogElement) => {
    d.showModal();
    d.querySelector<HTMLElement>("[data-focus]")?.focus();
    return () => d.close();
  };
</script>

<dialog
  {@attach open} class={{ wide }}
  aria-labelledby={id}
  oncancel={(e) => {
    if (e.target !== e.currentTarget) return;
    e.preventDefault();
    onclose();
  }}
  onpointerdown={(e) => e.target === e.currentTarget && onclose()}
>
  <form
    method="dialog"
    novalidate
    onsubmit={(e) => {
      e.preventDefault();
      onsubmit?.();
    }}
  >
    <header class="row top">
      <div class="grow stack tight">
        <h2 {id}>{title}</h2>
        {#if text}<p class="dim">{text}</p>{/if}
      </div>
      <button type="button" class="btn plain icon sm" aria-label="Close" onclick={onclose}><Icon name="close" /></button>
    </header>
    {#if children}<div class="body stack">{@render children()}</div>{/if}
    {#if actions}<footer class="row wrap">{@render actions()}</footer>{/if}
  </form>
</dialog>

<style>
  dialog {
    width: min(460px, calc(100vw - 32px)); max-width: none; max-height: calc(100dvh - 48px); padding: 0; border: 1px solid var(--line); border-radius: 12px;
    background: var(--sheet); color: var(--ink); box-shadow: 0 18px 50px rgb(8 24 34 / .28); overflow: hidden;
  }
  dialog.wide { width: min(780px, calc(100vw - 32px)); }
  dialog::backdrop { background: rgb(9 26 36 / .5); }
  form { display: grid; grid-template-rows: auto minmax(0, 1fr) auto; max-height: inherit; }
  header { padding: 18px 14px 14px 20px; }
  .body { padding: 2px 20px 20px; overflow: auto; overscroll-behavior: contain; }
  footer { padding: 12px 20px; justify-content: flex-end; border-top: 1px solid var(--line); }
  @media (max-width: 760px) {
    dialog, dialog.wide { width: 100vw; margin: auto 0 0; border-radius: 14px 14px 0 0; border-width: 1px 0 0; max-height: calc(100dvh - 40px); }
    footer { padding-bottom: calc(12px + env(safe-area-inset-bottom)); }
    footer > :global(.btn) { flex: 1; }
  }
</style>
