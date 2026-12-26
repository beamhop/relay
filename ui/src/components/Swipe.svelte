<script module lang="ts">
  export interface SwipeAction { label: string; tone: "ok" | "bad"; run: () => void }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  /** A row that runs an action when swiped far enough by touch. The same actions are always available as buttons too. */
  let { left, right, children }: { left?: SwipeAction | false; right?: SwipeAction | false; children: Snippet } = $props();
  let dx = $state(0);
  let start: { x: number; y: number; on: boolean } | null = null;
  const act = $derived(dx < 0 ? left : dx > 0 ? right : undefined);
  const far = $derived(Math.abs(dx) > 96);

  function down(e: TouchEvent) {
    start = e.touches.length === 1 ? { x: e.touches[0].clientX, y: e.touches[0].clientY, on: false } : null;
  }
  function move(e: TouchEvent) {
    if (!start) return;
    const x = e.touches[0].clientX - start.x;
    const y = e.touches[0].clientY - start.y;
    if (!start.on) {
      if (Math.abs(y) > 10) start = null;
      else if (Math.abs(x) > 14) start.on = true;
      if (!start?.on) return;
    }
    e.stopPropagation();
    dx = (x < 0 ? left : right) ? Math.max(-150, Math.min(150, x)) : 0;
  }
  function up() {
    if (start?.on && far && act) act.run();
    start = null;
    dx = 0;
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="swipe" ontouchstart={down} ontouchmove={move} ontouchend={up} ontouchcancel={() => ((start = null), (dx = 0))}>
  {#if act}<div class={[`under ${act.tone}`, { far, right: dx < 0 }]}>{act.label}</div>{/if}
  <div class="over" style:translate={dx ? `${dx}px 0` : null}>{@render children()}</div>
</div>

<style>
  .swipe { position: relative; overflow-x: clip; touch-action: pan-y; }
  .over { position: relative; background: var(--sheet); }
  .under { position: absolute; inset: 0; display: flex; align-items: center; padding: 0 18px; font-weight: 700; }
  .under.right { justify-content: flex-end; }
  .under.ok { background: var(--ok-wash); color: var(--ok); }
  .under.bad { background: var(--bad-wash); color: var(--bad); }
  .under.far.ok { background: var(--ok); color: var(--sheet); }
  .under.far.bad { background: var(--bad-fill); color: #fff; }
</style>
