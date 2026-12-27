<script lang="ts">
  import Dialog from "../components/Dialog.svelte";
  import Failed from "../components/Failed.svelte";
  import Icon from "../components/Icon.svelte";
  import Loading from "../components/Loading.svelte";
  import Qr from "../components/Qr.svelte";
  import User from "../components/User.svelte";
  import { del, enc, items, post } from "../lib/api";
  import { ago, dateTime, device, plural } from "../lib/format";
  import { npub } from "../lib/nostr";
  import { roleName } from "../lib/people";
  import { pushSupported, savedTopics, subscribe, subscription, unsubscribe, type Topic } from "../lib/push";
  import { prefs, session } from "../lib/session.svelte";
  import type { Session } from "../lib/types";
  import { Action, ask, copy, query, withReauth } from "../lib/ui.svelte";
  import { create, supported } from "../lib/webauthn";

  const me = $derived(session.me!);
  const act = new Action();
  const reload = () => session.load();

  // ------------------------------------------------------------- password
  let changing = $state(false);
  let current = $state("");
  let pw = $state("");
  let again = $state("");
  async function setPassword() {
    if (pw.length < 10 || pw !== again) return;
    if (!(await act.run(() => post("/auth/password/set", { password: pw, currentPassword: current || undefined }), { done: me.hasPassword ? "Password changed" : "Password set" }))) return;
    [changing, current, pw, again] = [false, "", "", ""];
    void reload();
  }

  // ------------------------------------------------------------- two-factor
  let setup = $state.raw<{ secret: string; uri: string } | null>(null);
  let code = $state("");
  const digits = $derived(code.replace(/\s/g, ""));
  async function startTotp() {
    const r = await act.run(() => withReauth(me.hasPassword, (currentPassword) => post<{ secret: string; uri: string }>("/auth/totp/setup", { currentPassword })));
    if (r?.value) [setup, code] = [r.value, ""];
  }
  async function enableTotp() {
    if (!/^\d{6}$/.test(digits) || !(await act.run(() => post("/auth/totp/enable", { code: digits }), { done: "Two-factor sign-in is on" }))) return;
    setup = null;
    void reload();
  }
  async function disableTotp() {
    const a = await ask({ title: "Turn off two-factor sign-in?", text: "Your password alone will be enough to sign in. If you just used a code, wait for the next one.", confirm: "Turn off", danger: true, input: { label: "Code from your authenticator app", required: true } });
    if (a && (await act.run(() => post("/auth/totp/disable", { code: a.input.replace(/\s/g, "") }), { done: "Two-factor sign-in is off" }))) void reload();
  }

  // ------------------------------------------------------------- passkeys
  async function addPasskey() {
    const a = await ask({ title: "Add a passkey", text: "Your browser asks for your fingerprint, face, screen lock or security key next.", confirm: "Continue", input: { label: "Name", placeholder: device(navigator.userAgent) } });
    if (!a) return;
    const r = await act.run(async () => {
      const options = await withReauth(me.hasPassword, (currentPassword) => post<Record<string, any>>("/auth/passkey/register/options", { currentPassword }));
      if (!options) return false;
      let response;
      try {
        response = await create(options);
      } catch (e) {
        if ((e as Error).name === "InvalidStateError") throw new Error("This device already has a passkey for your account.");
        if ((e as Error).name === "NotAllowedError") return false; // cancelled in the browser's own dialog
        throw e;
      }
      await post("/auth/passkey/register/verify", { response, name: a.input || device(navigator.userAgent) });
      return true;
    }, { done: (ok) => (ok ? "Passkey added" : undefined) });
    if (r?.value) void reload();
  }
  async function removePasskey(id: string, name: string) {
    if (!(await ask({ title: `Remove “${name}”?`, text: "It can’t be used to sign in here any more.", confirm: "Remove", danger: true }))) return;
    const r = await act.run(() => withReauth(me.hasPassword, async (currentPassword) => (await del(`/auth/passkey/${enc(id)}`, { currentPassword }), true)), { done: (ok) => (ok ? "Passkey removed" : undefined) });
    if (r?.value) void reload();
  }

  // ------------------------------------------------------------- sessions
  const sessions = query(["sessions"], () => items<Session>("/auth/sessions"));
  const others = $derived(sessions.data?.filter((s) => !s.current).length ?? 0);
  const METHOD = { nostr: "a Nostr key", password: "a password", passkey: "a passkey", unknown: "an unknown method" };
  async function endOthers() {
    if (await ask({ title: "Sign out everywhere else?", text: `Ends ${plural(others, "other session")} and their notifications.`, confirm: "Sign out", danger: true }))
      await act.run(() => post<{ ended: number }>("/auth/sessions/end-others"), { done: (r) => `${plural(r.ended, "session")} ended`, keys: ["sessions"] });
  }

  // ------------------------------------------------------------- notifications
  let sub = $state.raw<PushSubscription | null | undefined>();
  let topics = $state(savedTopics());
  $effect(() => {
    subscription().then((s) => (sub = s), () => (sub = null));
  });
  const why = $derived(
    !pushSupported() ? (/iPhone|iPad/.test(navigator.userAgent) ? "On iPhone and iPad, first add this panel to your home screen (Share, Add to Home Screen) and open it from there." : isSecureContext ? "This browser doesn’t support push notifications." : "Notifications need the panel to be opened over https.")
      : session.system && !session.system.pushEnabled ? "Push notifications are turned off in the relay’s configuration." : "",
  );
  async function push(next: Topic[]) {
    const old = topics;
    topics = next;
    const r = await act.run(async () => (next.length ? await subscribe(next) : (await unsubscribe(), null)), { done: next.length ? (sub ? "Notifications updated" : "Notifications are on for this device") : "Notifications are off for this device" });
    if (r) sub = r.value;
    else topics = old;
  }
  const testPush = () => act.run(async () => {
    const r = await post<{ sent: number; devices: number; error: string | null }>("/push/test");
    if (r.sent < r.devices) throw new Error(`${r.devices - r.sent} of your ${plural(r.devices, "device")} couldn’t be reached: ${r.error}`);
    return r;
  }, { done: "Sent to all your devices" });
  const flip = (t: Topic, on: boolean) => {
    const base = sub ? topics : [];
    return push(on ? [...base, t] : base.filter((x) => x !== t));
  };
</script>

<div class="page loose">
  <div class="head">
    <h1>Account</h1>
    <button type="button" class="btn" onclick={() => session.signOut()}><Icon name="out" />Sign out</button>
  </div>
  <div class="row wrap"><User pubkey={me.pubkey} profile={me.profile} size={48} sub={roleName(me.role)} /><button type="button" class="link mono small any" title="Copy npub" onclick={() => copy(npub(me.pubkey), "npub copied")}>{npub(me.pubkey)}</button></div>

  <div class="cols">
    <section class="stack">
      <h2>Signing in</h2>
      <ul class="list">
        <li class="item row top"><div class="grow"><p>Password</p><p class="hint">{me.hasPassword ? "Set. Works with your name or npub." : "Not set. Add one to sign in without your Nostr key."}</p></div><button type="button" class="btn sm" onclick={() => (changing = true)}>{me.hasPassword ? "Change" : "Set password"}</button></li>
        <li class="item row top"><div class="grow"><p>Two-factor sign-in</p><p class="hint">{!me.hasPassword ? "Protects a password with a code from your phone. Set a password first." : me.hasTotp ? "On. Password sign-ins also ask for a code." : "Off. Your password alone is enough to sign in."}</p></div>
          {#if me.hasTotp}<button type="button" class="btn sm" disabled={act.busy} onclick={disableTotp}>Turn off</button>{:else}<button type="button" class="btn sm" disabled={!me.hasPassword || act.busy} onclick={startTotp}>Set up</button>{/if}</li>
        <li class="item stack">
          <div class="row top"><div class="grow"><p>Passkeys</p><p class="hint">Sign in with your fingerprint, face, screen lock or a security key.</p></div><button type="button" class="btn sm" disabled={!supported() || act.busy} onclick={addPasskey}>Add</button></div>
          {#if !supported()}<p class="hint">{isSecureContext ? "This browser doesn’t support passkeys." : "Passkeys need the panel to be opened over https."}</p>{/if}
          {#each me.passkeys as p (p.id)}
            <div class="row sub"><div class="grow"><p>{p.name || "Passkey"}</p><p class="hint">Added {ago(p.createdAt)}, {p.lastUsedAt ? `last used ${ago(p.lastUsedAt)}` : "never used"}</p></div><button type="button" class="btn plain icon sm" aria-label="Remove passkey {p.name}" disabled={act.busy} onclick={() => removePasskey(p.id, p.name)}><Icon name="trash" /></button></div>
          {/each}
        </li>
      </ul>
    </section>

    <section class="stack">
      <h2>Where you’re signed in</h2>
      {#if sessions.error}<Failed error={sessions.error} retry={sessions.reload} />
      {:else if !sessions.data}<Loading rows={2} />
      {:else}
        <ul class="list">
          {#each sessions.data as s (s.id)}
            <li class="item row top">
              <div class="grow"><p title={s.userAgent}>{device(s.userAgent)}{#if s.current} <span class="tag ok">This one</span>{/if}</p><p class="hint" title={dateTime(s.createdAt)}>{s.ip ?? "Unknown address"}, signed in with {METHOD[s.method]} {ago(s.createdAt)}{s.current ? "" : `, last active ${ago(s.lastSeenAt)}`}</p></div>
              {#if !s.current}<button type="button" class="btn sm" disabled={act.busy} onclick={() => act.run(() => del(`/auth/sessions/${enc(s.id)}`), { done: "Session ended", keys: ["sessions"] })}>Sign out</button>{/if}
            </li>
          {/each}
        </ul>
        {#if others > 1}<div><button type="button" class="btn" disabled={act.busy} onclick={endOthers}>Sign out everywhere else</button></div>{/if}
      {/if}
    </section>

    <section class="stack">
      <h2>Notifications on this device</h2>
      {#if why}<p class="dim">{why}</p>
      {:else}
        <label class="toggle"><span>New reports<br /><span class="hint">At most one a minute; the rest are added up.</span></span><input class="switch" type="checkbox" role="switch" checked={!!sub && topics.includes("reports")} disabled={sub === undefined || act.busy} onchange={(e) => { const el = e.currentTarget; void flip("reports", el.checked).then(() => (el.checked = !!sub && topics.includes("reports"))); }} /></label>
        <label class="toggle"><span>Problems with the relay<br /><span class="hint">Many refused events, high memory use, automatic bans and word filter reports.</span></span><input class="switch" type="checkbox" role="switch" checked={!!sub && topics.includes("alerts")} disabled={sub === undefined || act.busy} onchange={(e) => { const el = e.currentTarget; void flip("alerts", el.checked).then(() => (el.checked = !!sub && topics.includes("alerts"))); }} /></label>
        {#if sub}<div><button type="button" class="btn sm" disabled={act.busy} onclick={testPush}>Send a test</button></div>{/if}
      {/if}
      {#if session.install}<div><button type="button" class="btn" onclick={async () => { await session.install?.prompt(); session.install = null; }}>Install as an app</button></div>{/if}
    </section>

    <section class="stack">
      <h2>This browser</h2>
      <div class="toggle"><span id="theme">Theme</span>
        <div class="seg" role="group" aria-labelledby="theme">{#each [["system", "Device"], ["light", "Light"], ["dark", "Dark"]] as const as [v, l]}<button type="button" aria-pressed={prefs.theme === v} onclick={() => (prefs.theme = v)}>{l}</button>{/each}</div>
      </div>
      <label class="toggle"><span>Load pictures from other servers<br /><span class="hint">Those servers then see your IP address and when you look. When off, people get a flag instead of their picture, and media in notes loads when you click it. Media on this relay always loads, and reported media never does by itself.</span></span><input class="switch" type="checkbox" role="switch" bind:checked={() => prefs.remoteMedia, (v) => (prefs.remoteMedia = v)} /></label>
    </section>
  </div>
</div>

{#if changing}
  <Dialog title={me.hasPassword ? "Change password" : "Set a password"} onclose={() => (changing = false)} onsubmit={setPassword}>
    <input class="sr" type="text" autocomplete="username" value={npub(me.pubkey)} readonly tabindex="-1" aria-hidden="true" />
    {#if me.hasPassword}<div class="field"><label for="cur">Current password</label><input id="cur" class="input" type="password" autocomplete="current-password" data-focus bind:value={current} /><p class="hint">Can be left empty if you signed in with your Nostr key in the last 10 minutes.</p></div>{/if}
    <div class="field"><label for="pw">New password</label><input id="pw" class="input" type="password" autocomplete="new-password" data-focus={me.hasPassword ? undefined : true} aria-invalid={!!pw && pw.length < 10} bind:value={pw} /><p class="hint">At least 10 characters.</p></div>
    <div class="field"><label for="pw2">New password again</label><input id="pw2" class="input" type="password" autocomplete="new-password" aria-invalid={!!again && pw !== again} bind:value={again} />{#if again && pw !== again}<p class="hint bad">The passwords don’t match.</p>{/if}</div>
    {#snippet actions()}<button class="btn main" disabled={pw.length < 10 || pw !== again || act.busy}>{me.hasPassword ? "Change password" : "Set password"}</button>{/snippet}
  </Dialog>
{/if}
{#if setup}
  {const s = $derived(setup)}
  <Dialog title="Set up two-factor sign-in" text="Scan this with an authenticator app, then enter the code it shows." onclose={() => (setup = null)} onsubmit={enableTotp}>
    <Qr text={s.uri} label="QR code for your authenticator app" />
    <p class="small">Can’t scan it? <a href={s.uri}>Open it on this device</a>, or enter this key: <button type="button" class="link mono" onclick={() => copy(s.secret, "Key copied")}>{s.secret.replace(/(.{4})(?=.)/g, "$1 ")}</button></p>
    <div class="field"><label for="code">Code</label><input id="code" class="input" data-focus inputmode="numeric" autocomplete="one-time-code" maxlength="7" placeholder="123456" bind:value={code} /></div>
    {#snippet actions()}<button class="btn main" disabled={!/^\d{6}$/.test(digits) || act.busy}>Turn on</button>{/snippet}
  </Dialog>
{/if}

<style>
  .sub { padding-inline-start: 16px; border-inline-start: 2px solid var(--line); }
  section { align-self: start; }
</style>
