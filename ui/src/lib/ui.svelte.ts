/** Toasts, confirmations, API actions and data loading. */
import { ApiError, post } from "./api";

// ---------------------------------------------------------------- toasts
export interface Toast { id: number; tone: "ok" | "info" | "warn" | "bad"; title: string; text?: string; action?: { label: string; run: () => void }; key?: string; onclose?: () => void }
export const toasts = $state<Toast[]>([]);
let seq = 0;
export function toast(tone: Toast["tone"], title: string, o: Partial<Omit<Toast, "id" | "tone" | "title">> & { sticky?: boolean } = {}) {
  const { sticky, ...rest } = o;
  const id = ++seq;
  const old = o.key ? toasts.findIndex((t) => t.key === o.key) : -1;
  if (old >= 0) toasts.splice(old, 1);
  if (toasts.length > 3) toasts.shift();
  toasts.push({ id, tone, title, ...rest });
  if (!sticky) setTimeout(() => dismiss(id), o.action || o.text ? 9000 : 4500);
}
export function dismiss(id: number) {
  const i = toasts.findIndex((t) => t.id === id);
  if (i >= 0) toasts.splice(i, 1)[0].onclose?.();
}
export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

// ---------------------------------------------------------------- questions
export interface Question {
  title: string; text?: string; code?: string; confirm: string; danger?: boolean;
  input?: { label: string; placeholder?: string; type?: string; required?: boolean; mustBe?: string };
  options?: { key: string; label: string; on?: boolean }[];
}
export type Answer = { input: string; options: Record<string, boolean> };
export const asking = $state<{ q: Question | null }>({ q: null });
let answer: (a: Answer | null) => void = () => {};
/** Opens a dialog; null when it is cancelled. */
export function ask(q: Question): Promise<Answer | null> {
  answer(null);
  asking.q = q;
  return new Promise((r) => (answer = r));
}
export function reply(a: Answer | null) {
  asking.q = null;
  answer(a);
  answer = () => {};
}
export const leaveGuard = () => ask({ title: "Leave without saving?", text: "Your changes on this page will be lost.", confirm: "Discard changes", danger: true }).then((a) => !!a);

// ---------------------------------------------------------------- loading
const watchers = new Set<{ keys: string[]; reload: () => void }>();
/** Reloads the data on screen that carries one of these keys ("*": everything). */
export function refresh(...keys: string[]) {
  for (const w of [...watchers]) if (keys.includes("*") || w.keys.some((k) => keys.includes(k))) w.reload();
}

/**
 * Loads data now and whenever something `load` reads (before its first await) changes, one of `keys` is refreshed, or
 * `every` milliseconds pass while the page is visible. The previous data stays while new data loads.
 */
export function query<T>(keys: string[], load: (signal: AbortSignal) => Promise<T> | undefined, every?: () => number | undefined) {
  let data = $state.raw<T | undefined>();
  let error = $state.raw<unknown>();
  let loading = $state(true);
  let ctl: AbortController | undefined;
  const run = () => {
    ctl?.abort();
    const mine = (ctl = new AbortController());
    const p = load(mine.signal);
    if (!p) {
      loading = false;
      return;
    }
    loading = true;
    p.then(
      (d) => {
        if (mine.signal.aborted) return;
        [data, error, loading] = [d, undefined, false];
      },
      (e) => {
        if (mine.signal.aborted) return;
        [error, loading] = [e, false];
      },
    );
  };
  $effect(() => {
    run();
    return () => ctl?.abort();
  });
  $effect(() => {
    const w = { keys, reload: run };
    watchers.add(w);
    return () => watchers.delete(w);
  });
  $effect(() => {
    const ms = every?.();
    if (!ms) return;
    const t = setInterval(() => document.visibilityState === "visible" && run(), ms);
    return () => clearInterval(t);
  });
  return {
    get data() { return data; },
    set data(d) { data = d; },
    get error() { return error; },
    get loading() { return loading; },
    reload: run,
  };
}

/** Like `query` for a list loaded page by page. `load` gets the cursor the previous page returned as `next`. */
export function pages<T, C>(keys: string[], id: (item: T) => string | number, load: (cursor: C | undefined, signal: AbortSignal) => Promise<{ items: T[]; total?: number; next?: C }>) {
  let list = $state.raw<T[]>([]);
  let total = $state<number | undefined>();
  let next = $state.raw<C | undefined>();
  let error = $state.raw<unknown>();
  let loading = $state(true);
  let ready = $state(false);
  let ctl: AbortController | undefined;
  const run = (cursor?: C) => {
    ctl?.abort();
    const mine = (ctl = new AbortController());
    const p = load(cursor, mine.signal);
    loading = true;
    p.then(
      (r) => {
        if (mine.signal.aborted) return;
        const have = cursor === undefined ? [] : list;
        const seen = new Set(have.map(id));
        list = [...have, ...r.items.filter((x) => !seen.has(id(x)) && seen.add(id(x)))];
        [total, next, error, loading, ready] = [r.total, r.next, undefined, false, true];
      },
      (e) => {
        if (mine.signal.aborted) return;
        [error, loading] = [e, false];
      },
    );
  };
  $effect(() => {
    run();
    return () => ctl?.abort();
  });
  $effect(() => {
    const w = { keys, reload: () => run() };
    watchers.add(w);
    return () => watchers.delete(w);
  });
  return {
    get items() { return list; },
    get total() { return total; },
    get more() { return next !== undefined; },
    get error() { return error; },
    get loading() { return loading; },
    /** the first page has arrived */
    get ready() { return ready; },
    reload: () => run(),
    loadMore: () => !loading && next !== undefined && run(next),
  };
}
/** The next offset of an offset-paged list. */
export const offsetPage = <T>(r: { items: T[]; total: number }, offset = 0) => {
  const end = offset + r.items.length;
  return { items: r.items, total: r.total, next: r.items.length && end < r.total ? end : undefined };
};

// ---------------------------------------------------------------- changes
/** Runs a change: errors become a toast, `keys` are refreshed, and overlapping calls are ignored while one runs. */
export class Action {
  busy = $state(false);
  async run<T>(fn: () => Promise<T>, o: { done?: string | ((r: T) => string | undefined); keys?: string[] } = {}): Promise<{ value: T } | undefined> {
    if (this.busy) return;
    this.busy = true;
    try {
      const value = await fn();
      const text = typeof o.done === "function" ? o.done(value) : o.done;
      if (text) toast("ok", text);
      if (o.keys) refresh(...o.keys);
      return { value };
    } catch (e) {
      if ((e as Error).name !== "AbortError") toast("bad", message(e));
    } finally {
      this.busy = false;
    }
  }
}

/**
 * Security-sensitive changes need a recent sign-in: when the relay says so, asks for the current password and tries
 * again with it. Undefined when cancelled.
 */
export async function withReauth<T>(hasPassword: boolean, fn: (currentPassword?: string) => Promise<T>): Promise<T | undefined> {
  try {
    return await fn();
  } catch (e) {
    if (!(e instanceof ApiError && e.code === "reauth_required")) throw e;
    if (!hasPassword) {
      // the sign-in page leads back here
      if (await ask({ title: "Sign in again", text: "This change needs a recent sign-in. You’ll come back to this page and can repeat it.", confirm: "Sign in again" })) {
        await post("/auth/logout").catch(() => {});
        location.reload();
      }
      return undefined;
    }
  }
  const a = await ask({ title: "Confirm it’s you", text: "This change needs your password because you signed in a while ago.", confirm: "Continue", input: { label: "Current password", type: "password", required: true } });
  return a ? fn(a.input) : undefined;
}

export async function copy(text: string, what = "Copied") {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // no clipboard API on plain http
    const t = document.createElement("textarea");
    t.value = text;
    t.style.position = "fixed";
    (document.querySelector("dialog[open]") ?? document.body).append(t);
    t.select();
    document.execCommand("copy");
    t.remove();
  }
  toast("ok", what);
}

/** The rows ticked in a list; rows that leave the list are dropped. */
export function selection(ids: () => string[]) {
  let raw = $state.raw(new Set<string>());
  const set = $derived.by(() => {
    const all = new Set(ids());
    return new Set([...raw].filter((x) => all.has(x)));
  });
  return {
    get ids() { return [...set]; },
    get size() { return set.size; },
    get all() { return set.size > 0 && set.size === ids().length; },
    has: (id: string) => set.has(id),
    toggle(id: string) {
      const n = new Set(set);
      if (!n.delete(id)) n.add(id);
      raw = n;
    },
    toggleAll() {
      raw = set.size === ids().length ? new Set() : new Set(ids());
    },
    clear: () => void (raw = new Set()),
  };
}
