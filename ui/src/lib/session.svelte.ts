import { ApiError, get, post, whenSignedOut } from "./api";
import { router } from "./router.svelte";
import type { Me, Permission, SystemInfo } from "./types";

type Theme = "system" | "light" | "dark";
const stored = (k: string) => {
  try {
    return localStorage.getItem(k);
  } catch {
    return null;
  }
};
const store = (k: string, v: string | null) => {
  try {
    if (v === null) localStorage.removeItem(k);
    else localStorage.setItem(k, v);
  } catch {
    /* storage blocked: the choice lasts until the page is closed */
  }
};

/** Choices kept in this browser. */
class Prefs {
  #theme = $state<Theme>("system");
  #remote = $state(stored("beamhop:remote-media") === "1");
  constructor() {
    const t = stored("beamhop:theme");
    if (t === "light" || t === "dark") this.#theme = t;
  }
  get theme() { return this.#theme; }
  set theme(t: Theme) {
    this.#theme = t;
    store("beamhop:theme", t === "system" ? null : t);
    if (t === "system") delete document.documentElement.dataset.theme;
    else document.documentElement.dataset.theme = t;
    paintBar();
  }
  /** load pictures and video from other servers without asking */
  get remoteMedia() { return this.#remote; }
  set remoteMedia(on: boolean) {
    this.#remote = on;
    store("beamhop:remote-media", on ? "1" : null);
  }
}
export const prefs = new Prefs();
/** The browser's own bar follows the page background. */
export function paintBar() {
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content", getComputedStyle(document.documentElement).getPropertyValue("--water").trim());
}

class Session {
  me = $state.raw<Me | null>(null);
  system = $state.raw<SystemInfo | null>(null);
  state = $state<"loading" | "in" | "out" | "offline">("loading");

  /** the browser's offer to install the panel as an app, which it makes once, soon after loading */
  install = $state.raw<(Event & { prompt(): Promise<unknown> }) | null>(null);

  constructor() {
    whenSignedOut(() => this.end());
  }
  can = (p?: Permission | string) => !p || !!this.me?.permissions.includes(p as Permission);
  async load() {
    try {
      this.begin(await get<Me>("/auth/me"));
    } catch (e) {
      if (e instanceof ApiError && (e.status === 401 || e.status === 403)) this.state = "out";
      else if (this.state !== "in") this.state = "offline";
    }
  }
  begin(me: Me) {
    this.me = me;
    this.state = "in";
    void get<SystemInfo>("/system").then((s) => (this.system = s), () => {});
  }
  end() {
    this.me = null;
    this.system = null;
    this.state = "out";
  }
  async signOut() {
    // the next sign-in starts on the first page; unsaved changes can still stop this
    await router.go("/", true);
    if (router.path !== "/") return;
    // this browser must not keep receiving the account's notifications
    await import("./push").then((p) => p.unsubscribe()).catch(() => {});
    await post("/auth/logout").catch(() => {});
    this.end();
  }
}
export const session = new Session();
