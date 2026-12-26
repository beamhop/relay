<script lang="ts">
  import Asker from "./components/Asker.svelte";
  import Mark from "./components/Mark.svelte";
  import Shell from "./components/Shell.svelte";
  import Toasts from "./components/Toasts.svelte";
  import { router } from "./lib/router.svelte";
  import { session } from "./lib/session.svelte";
  import { asking } from "./lib/ui.svelte";

  $effect(() => {
    if (session.state === "out" && router.path !== "/login") {
      const from = router.path === "/" ? "" : `?next=${encodeURIComponent(router.path + (router.query.size ? `?${router.query}` : ""))}`;
      router.guard = null;
      void router.go(`/login${from}`, true);
    }
    if (session.state === "in" && router.path === "/login") {
      const next = router.query.get("next");
      void router.go(next?.startsWith("/") && !next.startsWith("//") ? next : "/", true);
    }
  });
</script>

{#if session.state === "in" && router.path !== "/login"}
  <Shell />
{:else if session.state === "out" && router.path === "/login"}
  {#await import("./pages/Login.svelte") then { default: Login }}<Login />{/await}
{:else if session.state === "offline"}
  <main class="alone stack">
    <Mark size={44} />
    <h1>Can’t reach the relay</h1>
    <p class="dim">Check your connection, or that the relay is running, and try again.</p>
    <div><button class="btn main" onclick={() => { session.state = "loading"; void session.load(); }}>Try again</button></div>
  </main>
{/if}
<Toasts />
{#if asking.q}{#key asking.q}<Asker q={asking.q} />{/key}{/if}

<style>
  .alone { min-height: 100dvh; align-content: center; padding: 32px; max-width: 460px; margin: 0 auto; }
</style>
