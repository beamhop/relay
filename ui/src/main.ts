import { mount } from "svelte";
import "./app.css";
import App from "./App.svelte";
import { below, BASE, router } from "./lib/router.svelte";
import { paintBar, session } from "./lib/session.svelte";
import { refresh, toast } from "./lib/ui.svelte";

router.start();
addEventListener("beforeinstallprompt", (e) => {
  e.preventDefault();
  session.install = e as typeof session.install;
});
addEventListener("appinstalled", () => (session.install = null));
void session.load();
mount(App, { target: document.getElementById("app")! });
paintBar();
matchMedia("(prefers-color-scheme: dark)").addEventListener("change", paintBar);

// coming back to the panel shows current data
let left = 0;
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") left = Date.now();
  else if (Date.now() - left > 60_000) refresh("*");
});

if (import.meta.env.PROD && "serviceWorker" in navigator) {
  const sw = navigator.serviceWorker;
  let updating = false;
  const offer = (w: ServiceWorker | null) => {
    if (!w || !sw.controller) return;
    toast("info", "A new version is ready", {
      key: "update", sticky: true,
      action: { label: "Update now", run: () => { updating = true; w.postMessage("skip-waiting"); } },
    });
  };
  sw.addEventListener("controllerchange", () => updating && location.reload());
  sw.addEventListener("message", (e) => {
    const url = (e.data as { navigate?: string } | null)?.navigate;
    if (!url) return;
    const u = new URL(url, location.origin);
    if (u.pathname.startsWith(BASE)) void router.go(below(u.pathname) + u.search);
  });
  void sw.register(`${BASE}/sw.js`, { scope: `${BASE}/`, updateViaCache: "none" }).then(
    (reg) => {
      if (!reg) return;
      offer(reg.waiting);
      reg.addEventListener("updatefound", () => {
        const w = reg.installing;
        w?.addEventListener("statechange", () => w.state === "installed" && offer(w));
      });
      setInterval(() => void reg.update().catch(() => {}), 3600_000);
      document.addEventListener("visibilitychange", () => document.visibilityState === "visible" && void reg.update().catch(() => {}));
    },
    (e) => console.warn("service worker:", e),
  );
}
