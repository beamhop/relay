<script lang="ts">
  import Icon from "../components/Icon.svelte";
  import Mark from "../components/Mark.svelte";
  import { ApiError, get, post } from "../lib/api";
  import { session } from "../lib/session.svelte";
  import type { Me, NostrEvent } from "../lib/types";
  import { message } from "../lib/ui.svelte";
  import { authenticate, supported } from "../lib/webauthn";

  type Template = Pick<NostrEvent, "kind" | "created_at" | "tags" | "content">;
  let way = $state<"start" | "key" | "password">("start");
  let busy = $state("");
  let error = $state("");
  let key = $state("");
  let login = $state("");
  let password = $state("");
  let totp = $state("");
  let needsCode = $state(false);

  async function run(what: string, fn: () => Promise<{ me: Me } | undefined>) {
    if (busy) return;
    [busy, error] = [what, ""];
    try {
      const r = await fn();
      if (r) session.begin(r.me);
    } catch (e) {
      if (e instanceof ApiError && e.code === "totp_required") needsCode = true;
      else if ((e as Error).name === "NotAllowedError") error = "The passkey request was cancelled or timed out.";
      else error = message(e);
    } finally {
      busy = "";
    }
  }
  async function signed(sign: (t: Template) => Promise<NostrEvent> | NostrEvent) {
    const { challenge, url } = await get<{ challenge: string; url: string }>("/auth/challenge");
    const event = await sign({ kind: 27235, created_at: Math.floor(Date.now() / 1000), tags: [["u", url], ["method", "POST"], ["challenge", challenge]], content: "" });
    return post<{ me: Me }>("/auth/nostr", { event });
  }
  const extension = () =>
    run("extension", () => {
      const nostr = (window as { nostr?: { signEvent(t: Template): Promise<NostrEvent> } }).nostr;
      if (!nostr) throw new Error("No Nostr extension found in this browser. Install one, such as Alby or nos2x, and reload the page.");
      return signed((t) => nostr.signEvent(t));
    });
  const privateKey = () =>
    run("key", async () => {
      const { parseSecret, sign } = await import("../lib/sign");
      const secret = parseSecret(key);
      if (!secret) throw new Error("That isn’t a private key. It starts with nsec1, or has 64 hex characters.");
      try {
        return await signed((t) => sign(t, secret));
      } finally {
        secret.fill(0);
        key = "";
      }
    });
  const passkey = () =>
    run("passkey", async () => post<{ me: Me }>("/auth/passkey/login/verify", { response: await authenticate(await post<Record<string, any>>("/auth/passkey/login/options")) }));
  const withPassword = () => run("password", () => post<{ me: Me }>("/auth/password", { login: login.trim(), password, totp: totp.replace(/\s/g, "") || undefined }));
  const back = () => {
    [way, error, key, password, totp, needsCode] = ["start", "", "", "", "", false];
  };
</script>

<main>
  <div class="sea" aria-hidden="true">
    <svg viewBox="0 0 600 200" preserveAspectRatio="xMaxYMid meet"><path d="M-40 170a90 90 0 0 1 180 0a70 70 0 0 1 140 0a52 52 0 0 1 104 0a36 36 0 0 1 72 0" /><circle cx="456" cy="170" r="9" /></svg>
  </div>
  <div class="box stack">
    <Mark size={48} />
    <h1>Sign in to {location.host}</h1>
    {#if error}<div class="note bad" role="alert">{error}</div>{/if}

    {#if way === "start"}
      <p class="dim">Use the account the relay’s owner gave a role.</p>
      <div class="ways stack">
        <button class="btn main" disabled={!!busy} onclick={extension}>{busy === "extension" ? "Waiting for your extension…" : "Nostr extension"}</button>
        {#if supported()}<button class="btn" disabled={!!busy} onclick={passkey}>{busy === "passkey" ? "Waiting for your passkey…" : "Passkey"}</button>{/if}
        <button class="btn" disabled={!!busy} onclick={() => ((way = "password"), (error = ""))}>Password</button>
        <button class="btn" disabled={!!busy} onclick={() => ((way = "key"), (error = ""))}>Private key</button>
      </div>
    {:else if way === "key"}
      <form class="stack" onsubmit={(e) => { e.preventDefault(); void privateKey(); }}>
        <div class="field">
          <label for="key">Private key</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input id="key" class="input" type="password" autocomplete="off" autofocus placeholder="nsec1…" bind:value={key} />
          <p class="hint">Your key signs the login in this browser. It isn’t sent to the relay or saved.</p>
        </div>
        <div class="row"><button class="btn main" disabled={!key.trim() || !!busy}>{busy ? "Signing in…" : "Sign in"}</button><button type="button" class="btn plain" onclick={back}><Icon name="back" />Other ways</button></div>
      </form>
    {:else}
      <form class="stack" onsubmit={(e) => { e.preventDefault(); void withPassword(); }}>
        <div class="field">
          <label for="login">Name or npub</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input id="login" class="input" autocomplete="username" autocapitalize="off" spellcheck="false" autofocus required bind:value={login} />
        </div>
        <div class="field"><label for="password">Password</label><input id="password" class="input" type="password" autocomplete="current-password" required bind:value={password} /></div>
        {#if needsCode}
          <div class="field">
            <label for="totp">Code from your authenticator app</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input id="totp" class="input" inputmode="numeric" autocomplete="one-time-code" maxlength="7" autofocus bind:value={totp} />
          </div>
        {/if}
        <div class="row"><button class="btn main" disabled={!login.trim() || !password || (needsCode && !totp) || !!busy}>{busy ? "Signing in…" : "Sign in"}</button><button type="button" class="btn plain" onclick={back}><Icon name="back" />Other ways</button></div>
      </form>
    {/if}
  </div>
</main>

<style>
  main { min-height: 100dvh; display: grid; grid-template-columns: minmax(0, 1.1fr) minmax(400px, 1fr); }
  .sea { background: var(--ocean); display: grid; align-items: end; overflow: hidden; }
  .sea svg { width: 100%; margin-bottom: 14vh; }
  .sea path { fill: none; stroke: var(--data); stroke-width: 6; stroke-linecap: round; stroke-linejoin: round; }
  .sea circle { fill: var(--beam); }
  .box { align-content: center; gap: 18px; padding: 40px clamp(24px, 6vw, 88px); background: var(--sheet); }
  .box > :global(*) { max-width: 380px; width: 100%; }
  .box > :global(svg) { width: 48px; }
  h1 { overflow-wrap: anywhere; }
  .ways { gap: 8px; }
  .ways .btn { min-height: 42px; }
  @media (max-width: 860px) {
    main { grid-template-columns: 1fr; grid-template-rows: 22dvh 1fr; }
    .sea svg { height: 22dvh; margin: 0; }
    .box { align-content: start; padding-top: 32px; }
  }
</style>
