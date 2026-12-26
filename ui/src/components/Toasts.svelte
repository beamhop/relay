<script lang="ts">
  import { dismiss, toasts } from "../lib/ui.svelte";
  import Icon from "./Icon.svelte";

  let box: HTMLElement;
  $effect(() => {
    // shown again for every message, so it stays above a dialog opened since
    if (!toasts.length) return;
    if (box.matches(":popover-open")) box.hidePopover();
    box.showPopover();
  });
</script>

<div bind:this={box} popover="manual" role="status" aria-live="polite">
  {#each toasts as t (t.id)}
    <div class="toast {t.tone}">
      <span class="mark"><Icon name={t.tone === "ok" ? "check" : t.tone === "info" ? "live" : "warn"} /></span>
      <div class="grow">
        <p class="strong">{t.title}</p>
        {#if t.text}<p class="small">{t.text}</p>{/if}
        {#if t.action}
          <button class="link" onclick={() => { t.action?.run(); dismiss(t.id); }}>{t.action.label}</button>
        {/if}
      </div>
      <button class="btn plain icon sm" aria-label="Dismiss" onclick={() => dismiss(t.id)}><Icon name="close" size={16} /></button>
    </div>
  {/each}
</div>

<style>
  [popover] { position: fixed; inset: 14px 0 auto; margin: 0 auto; padding: 0; border: 0; background: none; overflow: visible; width: min(360px, calc(100vw - 24px)); }
  [popover]:popover-open { display: grid; gap: 8px; }
  .toast { display: flex; gap: 10px; align-items: flex-start; padding: 11px 8px 11px 13px; border-radius: 9px; background: var(--ink); color: var(--sheet); box-shadow: 0 8px 28px rgb(8 24 34 / .28); animation: in .16s ease-out; }
  .toast .btn { color: inherit; margin: -3px 0; }
  .toast .btn:hover { background: color-mix(in srgb, var(--sheet) 15%, transparent); }
  .toast .link { color: inherit; text-decoration-color: currentColor; }
  .mark { margin-top: 1px; }
  .ok .mark { color: light-dark(#7fd6aa, #1b6642); }
  .warn .mark { color: light-dark(#f1c465, #7a5000); }
  .bad .mark { color: light-dark(#ff9d84, #ab3216); }
  p { color: inherit; }
  .toast { --bad: inherit; }
  @keyframes in { from { opacity: 0; translate: 0 -8px; } }
  @media (max-width: 760px) { [popover] { top: calc(56px + env(safe-area-inset-top)); } }
</style>
