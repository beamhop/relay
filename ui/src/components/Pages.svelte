<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import Empty from "./Empty.svelte";
  import Failed from "./Failed.svelte";
  import Loading from "./Loading.svelte";

  /** What a paged list shows around its rows: loading, failure, emptiness, and more rows as you scroll. */
  let { list, empty, text, children }: {
    list: { items: T[]; more: boolean; error: unknown; loading: boolean; ready: boolean; reload: () => void; loadMore: () => void };
    empty: string; text?: string; children: Snippet;
  } = $props();
  const seen = (el: Element) => {
    const o = new IntersectionObserver((e) => e.some((x) => x.isIntersecting) && !list.error && list.loadMore(), { rootMargin: "600px" });
    // observed again after every page: one that doesn't fill the screen must bring in the next
    void list.items.length;
    o.observe(el);
    return () => o.disconnect();
  };
</script>

{#if list.error && !list.items.length}
  <Failed error={list.error} retry={list.reload} />
{:else if !list.ready}
  <Loading />
{:else if !list.items.length}
  <Empty title={empty} {text} />
{:else}
  <div class={{ old: list.loading && !list.more }}>{@render children()}</div>
  {#if list.error}<Failed error={list.error} retry={list.loadMore} />{/if}
  {#if list.more}<button {@attach seen} type="button" class="btn more" disabled={list.loading} onclick={list.loadMore}>{list.loading ? "Loading…" : "Load more"}</button>{/if}
{/if}

<style>
  .old { opacity: .75; }
  .more { justify-self: start; }
</style>
