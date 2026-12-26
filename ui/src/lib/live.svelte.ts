import { API } from "./api";
import { nameOf } from "./nostr";
import { below, router } from "./router.svelte";
import type { Alert, Report, Snapshot, StreamedEvent } from "./types";
import { refresh, toast } from "./ui.svelte";

const KEEP = 90; // three minutes, one snapshot every two seconds

/** The one server-sent event stream the whole panel shares. */
class Live {
  snapshot = $state.raw<Snapshot | null>(null);
  history = $state.raw<Snapshot[]>([]);
  open = $state(false);
  #source: EventSource | null = null;
  #retry = 0;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #running = false;
  #events: { kinds: number[]; fn: (e: StreamedEvent) => void } | null = null;
  #reports: Report[] = [];
  #unseen = 0;

  start() {
    if (this.#running) return;
    this.#running = true;
    this.#connect();
  }
  stop() {
    this.#running = false;
    clearTimeout(this.#timer);
    this.#source?.close();
    this.#source = null;
    [this.snapshot, this.history, this.open] = [null, [], false];
  }
  /** Also receive the events clients publish, of these kinds (none: all). Returns how to stop. */
  watch(kinds: number[], fn: (e: StreamedEvent) => void) {
    const mine = (this.#events = { kinds, fn });
    if (this.#running) this.#connect();
    return () => {
      if (this.#events !== mine) return;
      this.#events = null;
      if (this.#running) this.#connect();
    };
  }
  #connect() {
    clearTimeout(this.#timer);
    this.#source?.close();
    const w = this.#events;
    const es = (this.#source = new EventSource(`${API}/stream${w ? `?events=1${w.kinds.length ? `&kinds=${w.kinds.join(",")}` : ""}` : ""}`));
    const on = <T>(name: string, fn: (v: T) => void) =>
      es.addEventListener(name, (m) => {
        try {
          fn(JSON.parse((m as MessageEvent).data) as T);
        } catch (e) {
          console.warn(`stream: ${name}`, e);
        }
      });
    es.onopen = () => {
      this.#retry = 0;
      this.open = true;
    };
    es.onerror = () => {
      if (es !== this.#source) return;
      this.open = false;
      // the browser reconnects by itself after a dropped connection, but not after a refusal
      if (es.readyState === EventSource.CLOSED) this.#timer = setTimeout(() => this.#running && this.#connect(), Math.min(30_000, 1000 * 2 ** this.#retry++));
    };
    on<Snapshot>("snapshot", (s) => {
      this.snapshot = s;
      this.history = [...this.history.slice(1 - KEEP), s];
    });
    on<StreamedEvent>("event", (e) => this.#events?.fn(e));
    on<Alert>("alert", (a) =>
      toast(a.level === "critical" ? "bad" : a.level === "warning" ? "warn" : "info", a.title, {
        text: a.message,
        sticky: a.level === "critical",
        action: a.url ? { label: "Open", run: () => openUrl(a.url!) } : undefined,
      }),
    );
    on<Report>("report", (r) => {
      if (this.#reports.push(r) === 1) setTimeout(() => this.#flushReports(), 2000);
    });
  }
  /** A burst of reports reloads the lists once and shows one toast that counts them. */
  #flushReports() {
    const [r] = this.#reports;
    this.#unseen += this.#reports.length;
    this.#reports = [];
    refresh("reports");
    const n = this.#unseen;
    toast("warn", n === 1 ? `New report: ${r.type}` : `${n} new reports`, {
      key: "reports",
      text: n === 1 ? `${nameOf(r.reporter, r.reporterProfile)} reported ${nameOf(r.targetPubkey, r.targetProfile)}` : undefined,
      action: { label: "Review", run: () => void router.go("/reports") },
      onclose: () => (this.#unseen = 0),
    });
  }
}
export const live = new Live();

export function openUrl(url: string) {
  const u = new URL(url, location.origin);
  if (!u.protocol.startsWith("http")) return;
  if (u.origin !== location.origin && !u.pathname.startsWith("/admin")) window.open(u, "_blank", "noopener,noreferrer");
  else void router.go(below(u.pathname) + u.search);
}
