// Service worker: keeps the app shell for offline starts and shows push notifications. /admin/api is never cached.
const CACHE = "beamhop-__VERSION__";
const FILES = __FILES__;
const SCOPE = self.registration.scope;
const at = (p) => new URL(p, SCOPE).href;

self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(FILES.map((f) => new Request(at(f), { cache: "reload" })))));
  // the first install takes over straight away; an update waits until the panel asks (see "skip-waiting")
  if (!self.registration.active) self.skipWaiting();
});

self.addEventListener("message", (e) => {
  if (e.data === "skip-waiting") self.skipWaiting();
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches
      .keys()
      .then((keys) => Promise.all(keys.filter((k) => k.startsWith("beamhop-") && k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== "GET" || !url.href.startsWith(SCOPE) || url.pathname.startsWith(new URL(at("api/")).pathname)) return;
  if (e.request.mode === "navigate") {
    // the page itself comes from the relay when it can, so a new version shows up on the next visit
    e.respondWith(fetch(e.request).catch(async () => (await caches.match(at("index.html"))) ?? Response.error()));
    return;
  }
  e.respondWith(caches.match(e.request, { ignoreVary: true }).then((hit) => hit ?? fetch(e.request)));
});

self.addEventListener("push", (e) => {
  let d = {};
  try {
    d = e.data?.json() ?? {};
  } catch {
    d = { body: e.data?.text() };
  }
  e.waitUntil(
    self.registration.showNotification(d.title || "beamhop", {
      body: d.body ?? "",
      tag: d.tag,
      icon: at("icons/icon-192.png"),
      badge: at("icons/icon-192.png"),
      data: { url: d.url },
    }),
  );
});

/** The relay links to its public URL, but the panel may be installed from another address: keep only the path. */
function target(raw) {
  if (!raw) return SCOPE;
  const scope = new URL(SCOPE);
  try {
    const u = new URL(raw, scope);
    const path = u.pathname + u.search + u.hash;
    return new URL(u.pathname.startsWith(scope.pathname) ? path : scope.pathname + path.replace(/^\/+/, ""), scope.origin).href;
  } catch {
    return SCOPE;
  }
}

self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const url = target(e.notification.data?.url);
  e.waitUntil(
    (async () => {
      for (const c of await self.clients.matchAll({ type: "window", includeUncontrolled: true })) {
        if (!c.url.startsWith(SCOPE)) continue;
        await c.focus();
        c.postMessage({ navigate: url });
        return;
      }
      await self.clients.openWindow(url);
    })(),
  );
});
