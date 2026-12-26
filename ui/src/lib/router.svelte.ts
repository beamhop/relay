import type { Component } from "svelte";

export const BASE = "/admin";
type Params = Record<string, string>;

/** "/users/:pubkey" against a path below the base; null when it doesn't match. */
export function match(pattern: string, path: string): Params | null {
  const a = pattern.split("/").filter(Boolean);
  const b = path.split("/").filter(Boolean);
  if (a.length !== b.length) return null;
  const out: Params = {};
  for (let i = 0; i < a.length; i++) {
    if (a[i][0] !== ":") {
      if (a[i] !== b[i]) return null;
      continue;
    }
    try {
      out[a[i].slice(1)] = decodeURIComponent(b[i]);
    } catch {
      return null;
    }
  }
  return out;
}
/** The path below the base: "/admin/users" → "/users" */
export const below = (pathname: string) => (pathname.startsWith(BASE) ? pathname.slice(BASE.length) : pathname).replace(/\/+$/, "") || "/";
export const href = (to: string) => BASE + (to === "/" ? "/" : to);

class Router {
  path = $state("/");
  query = $state.raw(new URLSearchParams());
  /** asks before leaving a page with unsaved changes; true lets the navigation go on */
  guard: (() => Promise<boolean>) | null = null;
  #url = "";

  start() {
    this.#sync();
    addEventListener("popstate", async () => {
      if (this.guard) {
        const wanted = location.href;
        history.pushState(null, "", this.#url);
        if (!(await this.guard())) return;
        this.guard = null;
        history.replaceState(null, "", wanted);
      }
      this.#sync();
    });
    addEventListener("beforeunload", (e) => this.guard && e.preventDefault());
    document.addEventListener("click", (e) => {
      const a = (e.target as Element).closest?.("a");
      if (!a || e.defaultPrevented || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || a.target || a.hasAttribute("download")) return;
      const u = new URL(a.href, location.href);
      if (u.origin !== location.origin || !(u.pathname === BASE || u.pathname.startsWith(`${BASE}/`)) || u.pathname.startsWith(`${BASE}/api/`)) return;
      e.preventDefault();
      this.go(below(u.pathname) + u.search);
    });
  }
  #sync() {
    this.#url = location.href;
    this.path = below(location.pathname);
    this.query = new URLSearchParams(location.search);
  }
  async go(to: string, replace = false) {
    const from = this.path;
    if (this.guard && below(new URL(href(to), location.origin).pathname) !== from) {
      if (!(await this.guard())) return;
      this.guard = null;
    }
    history[replace ? "replaceState" : "pushState"](null, "", href(to));
    this.#sync();
    if (this.path !== from) scrollTo(0, 0);
  }
  /** Changes query parameters of the current page; empty values are removed. */
  set(q: Record<string, string | undefined>, replace = true) {
    const p = new URLSearchParams(this.query);
    for (const [k, v] of Object.entries(q)) {
      if (v) p.set(k, v);
      else p.delete(k);
    }
    const s = p.toString();
    return this.go(this.path + (s && `?${s}`), replace);
  }
}
export const router = new Router();

export interface Route { path: string; title: string; perm?: string; load: () => Promise<{ default: Component<any> }> }
