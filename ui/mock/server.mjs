// A stand-in for the relay's admin API, for working on the panel: node mock/server.mjs, then open http://localhost:4000/admin/
// Serves ui/dist with the relay's security headers and keeps made-up data in memory. Any login works; the password login takes
// "password", the authenticator code is 123456. ROLE=viewer|moderator|admin|owner picks the role, PORT the port.
import { createHash, randomBytes } from "node:crypto";
import { existsSync, readFileSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const PORT = Number(process.env.PORT ?? 4000);
const DIST = join(dirname(fileURLToPath(import.meta.url)), "../dist");
const ORIGIN = `http://localhost:${PORT}`;
const CSP =
  "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob: https: http:; media-src 'self' data: blob: https: http:; font-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

// ---------------------------------------------------------------- made-up data, the same on every start
let seed = 42;
const rnd = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff);
const int = (n) => Math.floor(rnd() * n);
const pick = (a) => a[int(a.length)];
const hex = (s) => createHash("sha256").update(String(s)).digest("hex");
const now = () => Math.floor(Date.now() / 1000);
const START = now();

const PERMISSIONS = "dashboard.view connections.manage users.view users.edit users.ban users.delete invites.manage ip.manage content.view content.private content.delete content.import content.export reports.view reports.resolve media.view media.moderate groups.view groups.manage settings.view settings.edit admins.manage plugins.view plugins.manage plugins.use audit.view".split(" ");
const ROLES = {
  owner: PERMISSIONS,
  admin: PERMISSIONS.filter((p) => p !== "admins.manage"),
  moderator: "dashboard.view users.view users.edit users.ban invites.manage content.view content.private content.delete reports.view reports.resolve media.view media.moderate groups.view settings.view plugins.view plugins.use".split(" "),
  viewer: "dashboard.view users.view content.view reports.view media.view groups.view settings.view plugins.view".split(" "),
};
const NAMES = "Marta Lindqvist,okonkwo,Tomás Reyes,birdwatcher,Priya N.,hodl_harbor,Yuki Tanabe,Elias Brandt,saltmarsh,Noor,fernweh,Dmitri V.,relaynerd,Ana Couto,quietkeys,Jonas Aalto,mira,The Tinkerer’s Almanac of Small Machines,zeynep,Oluwaseun A.,梅子,cryptid,Lars from the workshop,Ines".split(",");
const TEXTS = [
  "Tide tables for the week are up. Low water on Thursday is the one to go out for.", "gm. coffee first, then the inbox.", "Shipped the new antenna mount today. Two brackets, no drilling, survives a gale (tested by accident).",
  "Does anyone here run their own relay on a Raspberry Pi 5? Curious about memory use with ~200 clients.", "Photos from the morning walk https://photos.example.net/harbour-0412.jpg", "Reading https://example.org/essays/slow-networks/. The part about store-and-forward is excellent.",
  "The trick with sourdough is that there is no trick. You keep the jar alive and pay attention.", "LIMITED OFFER!!! double your sats in 24h https://spam.example.com/win?ref=77 dm me now", "nostr:npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg told me about this relay. Nice and quick here.",
  "Long one.\n\n" + "We rebuilt the greenhouse vents over the weekend, and what I expected to be an afternoon turned into two days of learning about wax actuators. ".repeat(9),
];
const PLACES = [["DE", "Germany", "Berlin", 52.5, 13.4, 9], ["US", "United States", "New York", 40.7, -74, 8], ["US", "United States", "Austin", 30.3, -97.7, 5], ["US", "United States", "San Francisco", 37.8, -122.4, 6], ["NL", "Netherlands", "Amsterdam", 52.4, 4.9, 7], ["GB", "United Kingdom", "London", 51.5, -0.1, 5], ["JP", "Japan", "Tokyo", 35.7, 139.7, 6], ["BR", "Brazil", "São Paulo", -23.5, -46.6, 4], ["NG", "Nigeria", "Lagos", 6.5, 3.4, 3], ["IN", "India", "Bengaluru", 13, 77.6, 4], ["AU", "Australia", "Melbourne", -37.8, 145, 2], ["CR", "Costa Rica", "San José", 9.9, -84.1, 2], ["FI", "Finland", "Helsinki", 60.2, 24.9, 3], ["ZA", "South Africa", "Cape Town", -33.9, 18.4, 1], ["CA", "Canada", "Toronto", 43.7, -79.4, 4], ["AR", "Argentina", "Buenos Aires", -34.6, -58.4, 2]];
const ME = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"; // the public key of the NIP-19 example nsec
const people = Array.from({ length: 164 }, (_, i) => {
  const pubkey = i ? hex(`user${i}`) : ME;
  const named = i < NAMES.length * 3 && i % 5 !== 4;
  const first = START - 86400 * (3 + int(400));
  return {
    pubkey, status: i % 23 === 7 ? "banned" : i % 31 === 9 ? "muted" : "active", allowed: i % 3 === 0, denied: i % 41 === 11, role: { 1: "admin", 2: "moderator", 3: "viewer" }[i] ?? null,
    notes: i % 9 === 1 ? "Met at the meetup in May. Runs the birding feed." : "", tags: i % 7 === 0 ? ["regular"] : i % 11 === 3 ? ["regular", "press"] : i % 13 === 5 ? ["watch"] : [],
    rateLimit: i % 17 === 3 ? { eventsPerMinute: 300 } : null, blossomQuota: i % 19 === 4 ? 5 * 1024 ** 3 : null, nip05Name: i % 6 === 1 ? `member${i}` : null, invitedBy: i % 8 === 2 ? ME : null,
    banReason: i % 23 === 7 ? "Spam" : null, allowReason: null, firstSeenAt: first, lastSeenAt: START - Math.floor(i ** 1.9 * 60) - 20, eventCount: Math.floor(4000 / (1 + i * 0.6)) + int(30),
    profile: named ? { name: NAMES[i % NAMES.length], display_name: NAMES[i % NAMES.length], about: i % 4 === 1 ? "Radio, tides and slow software.\nPosts are my own." : undefined, nip05: i % 6 === 1 ? `member${i}@relay.example.com` : undefined, picture: `https://pictures.example.net/${i}.jpg`, website: i % 10 === 1 ? "https://example.org/" : undefined } : undefined,
  };
});
people[0].role = process.env.ROLE ?? "owner";
let ROLE = people[0].role;
const profile = (pk) => people.find((p) => p.pubkey === pk)?.profile;
const event = (kind, content, tags = [], pubkey = pick(people).pubkey, created_at = START - int(86400 * 5)) => ({ id: randomBytes(0).length + hex(`${kind}${content}${created_at}${pubkey}${rnd()}`).slice(1), pubkey, created_at, kind, tags, content, sig: hex(created_at) + hex(pubkey) });
let events = [];
for (let i = 0; i < 420; i++) {
  const r = i % 14;
  const other = pick(people).pubkey;
  events.push(
    r < 6 ? event(1, pick(TEXTS), i % 3 ? [] : [["t", "relays"], ["p", other]])
    : r === 6 ? event(7, pick(["+", "🤙", "❤️"]), [["e", hex(i)], ["p", other]])
    : r === 7 ? event(6, JSON.stringify({ content: pick(TEXTS) }), [["e", hex(i)], ["p", other]])
    : r === 8 ? event(0, JSON.stringify(pick(people).profile ?? { name: "someone" }))
    : r === 9 ? event(30023, "# Notes on tides\n\nWater moves in two bulges…", [["d", "tides"], ["title", "Notes on tides"], ["summary", "Why the second high water of the day is lower than the first, and what that means for a morning launch."], ["image", "https://photos.example.net/tide.png"]])
    : r === 10 ? event(3, "", people.slice(0, 40 + int(60)).map((p) => ["p", p.pubkey]))
    : r === 11 ? event(9735, "", [["p", other], ["amount", "21000"]])
    : r === 12 ? event(1059, "A".repeat(900), [["p", other]])
    : event(10002, "", [["r", "wss://relay.example.com"], ["r", "wss://other.example.net"]]),
  );
}
events.sort((a, b) => b.created_at - a.created_at);
const notes = events.filter((e) => e.kind === 1);
const blobs = Array.from({ length: 70 }, (_, i) => {
  const type = i % 9 === 4 ? "video/mp4" : i % 13 === 7 ? "application/pdf" : i % 17 === 9 ? "audio/mpeg" : pick(["image/jpeg", "image/png", "image/webp"]);
  const sha256 = hex(`blob${i}`);
  return { sha256, size: 40_000 + int(type.startsWith("video") ? 60e6 : 4e6), type, owners: [pick(people).pubkey], createdAt: START - i * 7000 - int(5000), status: i % 11 === 2 ? "pending" : i % 16 === 5 ? "blocked" : "approved", moderatedBy: null, hasThumbnail: type.startsWith("image") || type.startsWith("video"), url: `${ORIGIN}/${sha256}` };
});
people[0].mcp = people[1].mcp = true;
const agent = (name, kind, pubkey, write, sensitive, lastUsedAt) => ({ id: hex(name + kind).slice(0, 16), pubkey, name, kind, host: kind === "oauth" ? "claude.ai" : "", write, sensitive, createdAt: START - 86400 * 12, lastUsedAt, lastIp: lastUsedAt && "203.0.113.9", expiresAt: START + 86400 * 78 });
let agents = [agent("Claude", "oauth", ME, true, false, START - 300), agent("Nightly report script", "key", ME, false, false, START - 86400), agent("Claude Code", "oauth", people[1].pubkey, true, true, null)];
const store = { main: { kind: "s3", endpoint: "https://3f1c9e.r2.cloudflarestorage.com", region: "auto", bucket: "relay-media", accessKeyId: "a81be0c94f", secretSet: true, publicUrl: "https://media.example.com" }, old: { kind: "disk", path: "/var/lib/beamhop/blobs" }, move: { running: true, done: 21, total: 70, bytes: 48e6, failed: 0, error: null } };
function storageView() {
  if (store.move.running && ++store.move.done >= store.move.total) { store.move.running = false; store.old = null; }
  return { enabled: true, url: "https://relay.example.com", ...store, configured: { kind: "disk", path: "/var/lib/beamhop/blobs" }, files: blobs.length, bytes: blobs.reduce((n, b) => n + b.size, 0), freeBytes: store.main.kind === "disk" ? 61e9 : null, defaultPath: "/var/lib/beamhop/blobs" };
}
const db = { engine: "lmdb", events: 8_412_907, bytes: 9.8e9, builtin: { events: 8_412_907, bytes: 9.8e9 }, postgres: null, trouble: null, copiedAt: null, move: { running: false, to: null, switch: true, phase: "", done: 0, total: 0, startedAt: 0, error: null } };
function databaseView() {
  const m = db.move;
  if (m.running && (m.done += 700_000) >= m.total) {
    Object.assign(m, { running: false, done: m.total });
    db.copiedAt = Math.floor(Date.now() / 1000);
    if (m.switch) db.engine = m.to === "postgres" ? "postgres" : "lmdb";
  }
  return db;
}
function moveDatabase({ body }) {
  if (body.url) db.postgres = { url: body.url.replace(/:[^:@/]*@/, "@"), schema: body.schema || "beamhop", passwordSet: true, tls: "verified" };
  db.move = { running: true, to: body.to, switch: body.switch !== false, phase: "copying", done: 0, total: body.to === "postgres" ? 8_412_907 : 2_100_000, startedAt: Math.floor(Date.now() / 1000), error: null };
  return db;
}
const daily = {
  enabled: true, minute: 210, keep: 7, s3: { endpoint: "https://3f1c9e.r2.cloudflarestorage.com", region: "auto", bucket: "relay-backups", accessKeyId: "a81be0c94f", secretSet: true }, passphraseSet: true,
  items: [1, 2, 3].map((d) => ({ key: `b${d}`, size: 21e6 - d * 3e5, at: START - d * 86400 })), error: null, triedAt: START - 86400, nextAt: START + 40000, progress: { running: false, done: 0, total: 0 },
};
let bk = { id: "", running: false, done: 0, total: 0, size: null, error: null };
function backup() {
  if (bk.running && (bk.done += 13e6) >= bk.total) Object.assign(bk, { running: false, size: 21e6, url: "https://relay.example.com/admin/api/server/backup/00" });
  return { ...bk, left: { files: 70, bytes: 310e6, storage: "disk" } };
}
const server = {
  url: "https://relay.example.com", events: 420, beforeRestore: true,
  values: { publicUrl: "https://relay.example.com", trustProxy: true, proxyIpHeader: "x-forwarded-for", trustedProxies: ["10.0.0.0/8"], prometheus: true, metricsRetentionDays: 90, pushSubject: "", logLevel: "info", logFormat: "text",
    blossom: { enabled: true, uploadsPerMinutePerIp: 60, uploadsPerMinutePerPubkey: 30, maxConcurrentUploads: 64, maxConcurrentUploadsPerIp: 8 } },
  metricsTokenSet: true, changed: ["publicUrl", "trustProxy"], geoip: { enabled: true, uploaded: false, built: START - 86400 * 20, type: "GeoLite2-City" },
  fixed: { host: "0.0.0.0", port: 8000, dataDir: "/var/lib/beamhop", workers: 0, queryThreads: 0, dbMaxGib: 1024, shutdownTimeoutMs: 10000, owners: [ME] },
};
let blocklist = [{ sha256: hex("bad1"), reason: "Reported as malware", createdAt: START - 90000, blockedBy: ME }, { sha256: hex("bad2"), reason: "", createdAt: START - 400000, blockedBy: null }];
const TYPES = ["spam", "spam", "nudity", "impersonation", "illegal", "profanity", "other"];
const reports = Array.from({ length: 34 }, (_, i) => {
  const reporter = pick(people);
  const target = notes[(i * 3) % notes.length];
  const kind = i % 6 === 3 ? "user" : i % 6 === 5 ? "blob" : i % 9 === 4 ? "gone" : "event";
  const blob = blobs[i % blobs.length];
  const targetPubkey = kind === "blob" ? blob.owners[0] : target.pubkey;
  const claimed = i % 8 === 2 && kind === "event" ? pick(people).pubkey : undefined;
  const type = TYPES[i % TYPES.length];
  const report = event(1984, i % 3 ? "" : "Same message in every thread since yesterday.", [["p", claimed ?? targetPubkey, type], ...(kind === "event" || kind === "gone" ? [["e", target.id, type]] : []), ...(kind === "blob" ? [["x", blob.sha256, type]] : [])], reporter.pubkey, START - i * 3400 - 100);
  const status = i < 19 ? "open" : i % 2 ? "resolved" : "dismissed";
  return {
    id: report.id, report, reporter: reporter.pubkey, reporterProfile: reporter.profile, targetPubkey, targetProfile: profile(targetPubkey), ...(claimed && { claimedPubkey: claimed, claimedProfile: profile(claimed) }),
    ...(kind === "event" && { targetEventId: target.id, targetEvent: target }), ...(kind === "gone" && { targetEventId: hex(`gone${i}`) }), ...(kind === "blob" && { targetBlob: blob.sha256 }),
    type, status, relatedCount: i % 5 === 0 ? 3 : 1, ...(status !== "open" && { resolution: { action: status === "dismissed" ? "dismiss" : "delete-event", by: ME, at: START - i * 1000, note: i % 4 === 0 ? "Second time this week" : undefined } }),
  };
});
let bans = Array.from({ length: 4 }, (_, i) => ({ id: hex(`ban${i}`), reason: i % 2 ? "" : "Spam link", by: i % 2 ? people[1].pubkey : ME, at: START - i * 50000 - 4000, byRole: "owner" }));
let groups = [["harbour", "Harbour watch", "Sightings, tides and who has the spare key."], ["relay-ops", "Relay operators", "Running relays without losing sleep."], ["x7f3a", "", ""], ["books", "Slow books club", "One book a season."]].map(([id, name, about], i) => ({
  id, name, about, picture: "", private: i === 1, closed: i % 2 === 1, restricted: i === 0, hidden: false, members: 12 + i * 31, createdAt: START - 86400 * (20 + i * 40), admins: people.slice(i, i + 2).map((p) => p.pubkey), memberList: people.slice(i, i + 12 + i * 31).map((p, j) => ({ pubkey: p.pubkey, roles: j < 2 ? ["admin"] : [] })),
}));
const invite = (o = {}) => {
  const code = randomBytes(9).toString("base64url");
  return { code, createdBy: ME, createdAt: now(), maxUses: 1, uses: 0, expiresAt: null, note: "", url: `https://relay.example.com/invite/${code}`, ...o };
};
let invites = [invite({ note: "Birding meetup", maxUses: 25, uses: 9 }), invite({ createdAt: START - 9e5, uses: 1 }), invite({ createdAt: START - 9e4, maxUses: 0, uses: 41, note: "Newsletter" }), invite({ createdAt: START - 3e6, expiresAt: START - 1e6 })];
let ipRules = [{ cidr: "203.0.113.0/24", action: "block", reason: "Scraper farm", createdAt: START - 80000 }, { cidr: "2001:db8:4::/48", action: "block", reason: "", createdAt: START - 990000 }, { cidr: "10.0.0.7", action: "allow", reason: "Our mirror", createdAt: START - 4e6 }];
const plugins = [
  { name: "country-rules", version: "0.3.1", description: "Accepts or refuses events by the country a client connects from.", enabled: true, status: "running", settingsSchema: { type: "object", required: ["mode"], properties: { mode: { type: "string", enum: ["allow", "block"], default: "block", description: "Whether the list below is allowed or blocked." }, countries: { type: "array", items: { type: "string" }, description: "Two-letter codes, such as DE." }, applyToMembers: { type: "boolean", default: false, title: "Also apply to members" }, limit: { type: ["integer", "null"], minimum: 1, description: "Events per minute from any one country." }, webhookSecret: { type: "string" }, message: { type: "string", maxLength: 500, default: "Not available in your region" }, advanced: { type: "object", properties: { cacheSeconds: { type: "integer", default: 300 }, weights: { type: "object" } } } } } },
  { name: "welcome-note", version: "1.0.0", description: "Sends new members a first note.", enabled: false, status: "disabled" },
  { name: "ocr-filter", version: "0.1.0", description: "Reads text in images and applies the word filters to it.", enabled: true, status: "error", error: "trap: out of fuel after 50,000,000 instructions in on_event" },
];
const pluginValues = { "country-rules": { mode: "block", countries: ["XX"], applyToMembers: false, limit: null } };
const settings = {
  info: { name: "Harbour relay", description: "A small relay for people who like water.", icon: "", banner: "", contact: "mailto:hello@example.com", pubkey: ME, termsOfService: "", postingPolicy: "" },
  access: { mode: "invite", authForRead: false, authForWrite: false, allowInboundToMembers: true },
  limits: { maxMessageBytes: 131072, maxEventBytes: 65536, maxSubscriptions: 30, maxFilters: 10, maxLimit: 500, defaultLimit: 100, maxEventTags: 2000, maxContentLength: 65536, minPowDifficulty: 0, createdAtUpperSec: 900, createdAtLowerSec: 0, eventsPerMinute: 120, reqPerMinute: 240, connectionsPerIp: 20, maxConnections: 0, maxTotalFilterWeight: 5000000 },
  moderation: { kindAllowlist: [], kindBlocklist: [30078], wordFilters: [{ id: "a1", pattern: "double your sats", isRegex: false, kinds: [], action: "reject", enabled: true }, { id: "a2", pattern: "(limited|exclusive) offer", isRegex: true, kinds: [1, 1111], action: "report", enabled: true }, { id: "a3", pattern: "t.me/", isRegex: false, kinds: [], action: "shadow", enabled: false }], autoBanReportThreshold: 5 },
  retention: { rules: [{ id: "r1", enabled: true, kinds: [7, 6], maxAgeDays: 90, maxPerPubkey: null, exemptPubkeys: [ME] }, { id: "r2", enabled: false, kinds: null, maxAgeDays: 730, maxPerPubkey: 5000, exemptPubkeys: [] }], intervalMinutes: 60, auditLogDays: 365 },
  nip05: { enabled: true, domain: "relay.example.com", relays: ["wss://relay.example.com"] }, groups: { enabled: true, creation: "members" }, search: { enabled: true },
  blossom: { maxUploadBytes: 100 * 1024 ** 2, defaultQuotaBytes: 1024 ** 3, allowedMimeTypes: ["image/*", "video/*", "audio/*", "application/pdf"], uploadAccess: "members", stripExif: false, thumbnails: true, requireApproval: true, maxTotalBytes: 100 * 1024 ** 3, minFreeBytes: 1024 ** 3 },
};
let auditId = 900;
const audit = [];
const log = (action, target = null, details = {}, actor = ME, at = now(), ip = "198.51.100.4") => audit.unshift({ id: ++auditId, at, actor, action, target, details, ip });
for (let i = 130; i > 0; i--) {
  const [a, t, d] = pick([["user.ban", hex(`user${i}`), { reason: "Spam", deleteEvents: true }], ["event.delete", hex(i), {}], ["settings.update", null, { limits: { eventsPerMinute: 120 } }], ["media.approve", hex(`blob${i % 70}`), {}], ["auth.login", null, { method: "passkey" }], ["ip.block", "203.0.113.0/24", { reason: "Scraper farm" }], ["retention.run", null, { deleted: 312 }]]);
  log(a, t, d, a === "retention.run" ? "system" : i % 4 ? ME : people[1].pubkey, START - i * 2900, a === "retention.run" ? null : "198.51.100.4");
}
const account = { hasPassword: true, hasTotp: false, passkeys: [{ id: "pk1", name: "Work laptop", createdAt: START - 5e6, lastUsedAt: START - 7000 }] };
let fresh = false; // the first sensitive change asks for the password
let sessions = [{ id: "s1", method: "nostr", createdAt: START - 300, lastSeenAt: START, expiresAt: START + 6e5, ip: "198.51.100.4", userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/140 Safari/537.36", current: true }, { id: "s2", method: "passkey", createdAt: START - 2e5, lastSeenAt: START - 4e3, expiresAt: START + 4e5, ip: "2001:db8::77", userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 Version/19.0 Mobile Safari/604.1", current: false }, { id: "s3", method: "password", createdAt: START - 9e5, lastSeenAt: START - 8e4, expiresAt: START + 1e5, ip: "198.51.100.90", userAgent: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", current: false }];
let conns = Array.from({ length: 37 }, (_, i) => {
  const p = PLACES[i % PLACES.length];
  return { id: `c${i}`, ip: i % 4 ? `198.51.100.${20 + (i % 9)}` : `2001:db8:${i}::1`, userAgent: pick([undefined, "Mozilla/5.0 (Windows NT 10.0) Chrome/140 Safari/537.36", "Mozilla/5.0 (Macintosh; Intel Mac OS X) Version/19 Safari/605.1.15", "strfry sync/1.0"]), authedPubkeys: i % 3 ? [] : [people[i].pubkey], subscriptions: 1 + int(14), connectedAt: Date.now() - int(8e7), messagesIn: 10 + int(4000), messagesOut: 100 + int(90000), geo: { country: p[0], city: p[2] } };
});

// ---------------------------------------------------------------- live numbers
const wave = (t, a = 1) => 1 + 0.35 * a * Math.sin(t / 13700) + 0.12 * Math.sin(t / 1900) + 0.1 * (hex(Math.floor(t / 60)).charCodeAt(0) % 7) / 7;
const snapshot = () => {
  const t = Date.now() / 1000;
  const r = Math.random();
  return { at: Date.now(), uptimeSec: now() - START + 1_209_600, connections: conns.length + 1204, authedConnections: 388, subscriptions: 7316, eventsInPerSec: 11 * wave(t) * (0.6 + r * 0.9), eventsOutPerSec: 1890 * wave(t), reqPerSec: 43 * (0.7 + r * 0.5), rejectedPerSec: r > 0.6 ? 2.4 * r : 0.4, totalEvents: 8_412_907, dbBytes: 11.4 * 1024 ** 3, mediaBytes: blobs.reduce((n, b) => n + b.size, 0), mediaCount: blobs.length, cpuPercent: 7 + r * 6, memoryRss: 412e6, memoryPrivate: 61e6, writeQueue: Math.floor(r * 9), reqLatencyP50: 0.2, reqLatencyP95: 3.2, reqLatencyP99: 12.8 };
};
const BASE = { connections: 1200, events_in: 640, events_out: 110_000, req: 2500, rejected: 38, cpu: 9, memory: 4.1e8, req_latency_p95: 3.2, blobs_uploaded: 3, blob_bytes_served: 6e7 };
const SUMMED = new Set(["events_in", "events_out", "req", "rejected", "blobs_uploaded", "blob_bytes_served"]);
const streams = new Set();
setInterval(() => {
  for (const s of streams) s.send("snapshot", snapshot());
}, 2000).unref?.();
setInterval(() => {
  const refused = Math.random() > 0.8;
  const e = { ...pick(events), created_at: now(), id: randomBytes(32).toString("hex") };
  const p = pick(PLACES);
  const msg = { event: e, status: refused ? "rejected" : "accepted", ...(refused && { reason: pick(["rate-limited: too many events", "restricted: this relay is invite-only; redeem an invite code first", "blocked: content not allowed by relay policy"]) }), ip: pick(conns)?.ip, country: p[0] };
  for (const s of streams) if (s.events && (!s.kinds || s.kinds.has(e.kind))) s.send("event", msg);
}, 350);

// ---------------------------------------------------------------- routes
class Fail extends Error {
  constructor(status, message, code) {
    super(message);
    Object.assign(this, { status, code });
  }
}
const need = (p) => {
  if (!ROLES[ROLE].includes(p)) throw new Fail(403, `missing permission: ${p}`, "missing_permission");
};
const find = (list, f) => list.find(f) ?? (() => { throw new Fail(404, "not found", "not_found"); })();
const page = (l, q) => ({ items: l.slice(Number(q.get("offset") ?? 0), Number(q.get("offset") ?? 0) + Number(q.get("limit") ?? 50)), total: l.length });
const me = () => ({ pubkey: ME, role: ROLE, permissions: ROLES[ROLE], ...account, profile: profile(ME) });
const matches = (f, e) =>
  (!f.ids || f.ids.includes(e.id)) && (!f.authors || f.authors.includes(e.pubkey)) && (!f.kinds || f.kinds.includes(e.kind)) && (!f.since || e.created_at >= f.since) && (!f.until || e.created_at <= f.until) &&
  (!f.search || e.content.toLowerCase().includes(f.search.toLowerCase())) && Object.entries(f).every(([k, v]) => k[0] !== "#" || e.tags.some((t) => t[0] === k[1] && v.includes(t[1])));
const eventView = (e) => ({ event: e, author: profile(e.pubkey), reports: reports.filter((r) => r.targetEventId === e.id && r.status === "open").length });
const reauth = (b) => {
  if (fresh || b.currentPassword === "password") return (fresh = true);
  throw new Fail(403, b.currentPassword ? "current password is incorrect" : "please confirm your password", b.currentPassword ? "invalid_credentials" : "reauth_required");
};
const remove = (pred) => {
  const n = events.length;
  events = events.filter((e) => !pred(e));
  return n - events.length;
};
const userAction = {
  ban: (u, b) => Object.assign(u, { status: "banned", banReason: b.reason ?? null }), unban: (u) => Object.assign(u, { status: "active", banReason: null }), mute: (u) => (u.status = "muted"), unmute: (u) => (u.status = "active"),
  allow: (u) => (u.allowed = true), disallow: (u) => (u.allowed = false), deny: (u) => (u.denied = true), undeny: (u) => (u.denied = false), "delete-events": (u) => remove((e) => e.pubkey === u.pubkey),
  delete: (u) => people.splice(people.indexOf(u), 1), "add-tag": (u, b) => (u.tags = [...new Set([...u.tags, b.tag])]), "remove-tag": (u, b) => (u.tags = u.tags.filter((t) => t !== b.tag)),
};
const resolveReport = (r, b) => {
  Object.assign(r, { status: b.action === "dismiss" ? "dismissed" : "resolved", resolution: { action: b.action, by: ME, at: now(), note: b.note } });
  if (b.action.startsWith("delete-") && b.action !== "delete-media") remove((e) => e.id === r.targetEventId);
};
const ladder = (q) => {
  const to = Number(q.get("to") ?? now());
  const from = Number(q.get("from") ?? to - 86400);
  return { from, to, step: Number(q.get("step") ?? 900), days: (to - from) / 86400 };
};

const routes = [
  ["GET", "/auth/challenge", () => ({ challenge: randomBytes(16).toString("hex"), expiresAt: now() + 300, url: `${ORIGIN}/admin/api/auth/nostr` })],
  ["POST", "/auth/nostr", ({ body }) => {
    const t = (n) => body.event?.tags?.find((x) => x[0] === n)?.[1];
    if (body.event?.kind !== 27235 || t("u") !== `${ORIGIN}/admin/api/auth/nostr` || t("method") !== "POST" || !t("challenge")) throw new Fail(401, "invalid auth event", "invalid_auth");
    return { login: true };
  }],
  ["POST", "/auth/password", ({ body }) => {
    if (body.password !== "password") throw new Fail(401, "invalid login or password", "invalid_credentials");
    if (account.hasTotp && body.totp !== "123456") throw new Fail(401, body.totp ? "invalid TOTP code" : "TOTP code required", body.totp ? "invalid_totp" : "totp_required");
    return { login: true };
  }],
  ["POST", "/auth/passkey/login/options", () => ({ challenge: randomBytes(32).toString("base64url"), rpId: "localhost", timeout: 60000, userVerification: "preferred" })],
  ["POST", "/auth/passkey/login/verify", () => ({ login: true })],
  ["POST", "/auth/logout", () => ({ logout: true })],
  ["GET", "/auth/me", me],
  ["GET", "/auth/sessions", () => ({ items: sessions })],
  ["DELETE", "/auth/sessions/:id", ({ p }) => void (sessions = sessions.filter((s) => s.id !== p.id))],
  ["POST", "/auth/sessions/end-others", () => { const n = sessions.length; sessions = sessions.filter((s) => s.current); return { ended: n - sessions.length }; }],
  ["POST", "/auth/password/set", ({ body }) => { if (account.hasPassword) reauth(body); account.hasPassword = true; return { me: me() }; }],
  ["POST", "/auth/totp/setup", ({ body }) => { reauth(body); return { secret: "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", uri: "otpauth://totp/Harbour%20relay:npub10elfcs4fr0l0?secret=JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP&issuer=Harbour%20relay&digits=6&period=30" }; }],
  ["POST", "/auth/totp/:what", ({ body, p }) => { if (body.code !== "123456") throw new Fail(400, "invalid TOTP code", "invalid_totp"); account.hasTotp = p.what === "enable"; return { me: me() }; }],
  ["POST", "/auth/passkey/register/options", ({ body }) => { reauth(body); return { challenge: randomBytes(32).toString("base64url"), rp: { id: "localhost", name: "Harbour relay" }, user: { id: Buffer.from(ME, "hex").toString("base64url"), name: "marta", displayName: "Marta" }, pubKeyCredParams: [{ type: "public-key", alg: -7 }, { type: "public-key", alg: -257 }], timeout: 60000, attestation: "none", excludeCredentials: [], authenticatorSelection: { residentKey: "preferred", userVerification: "preferred" } }; }],
  ["POST", "/auth/passkey/register/verify", ({ body }) => { if (!body.response?.response?.attestationObject) throw new Fail(400, "passkey verification failed", "passkey_failed"); account.passkeys.push({ id: body.response.id, name: body.name, createdAt: now(), lastUsedAt: null }); return { me: me() }; }],
  ["DELETE", "/auth/passkey/:id", ({ body, p }) => { reauth(body); account.passkeys = account.passkeys.filter((k) => k.id !== p.id); return { me: me() }; }],

  ["GET", "/system", () => ({ name: settings.info.name, version: "2.0.0", uptimeSec: snapshot().uptimeSec, dbEngine: "lmdb", dbBytes: snapshot().dbBytes, events: 8_412_907, nips: [1, 4, 5, 9, 11, 13, 17, 29, 40, 42, 45, 50, 56, 59, 62, 70, 77, 86, 98], relayPubkey: hex("relay"), publicUrl: "https://relay.example.com", wsUrl: "wss://relay.example.com", blossomEnabled: true, geoipEnabled: !process.env.NO_GEO, pushEnabled: true, searchEnabled: true, memoryRss: 412e6, memoryPrivate: 61e6, cpus: 2 }), "dashboard.view"],
  ["GET", "/dashboard/snapshot", snapshot, "dashboard.view"],
  ["GET", "/metrics/series", ({ q }) => {
    const { from, to, step } = ladder(q);
    const name = q.get("name");
    const points = [];
    if (name in BASE) for (let t = from; t < Math.min(to, now()); t += step) {
      const k = SUMMED.has(name) ? step / 60 : 1;
      const noise = 0.75 + (parseInt(hex(name + t).slice(0, 4), 16) / 65535) * 0.5;
      points.push({ t, v: BASE[name] * k * wave(t, name === "memory" ? 0.1 : 1) * (name === "memory" ? 1 : noise) * (name === "rejected" && Math.floor(t / 20000) % 5 === 0 ? 4 : 1) });
    }
    return { name, points };
  }, "dashboard.view"],
  ["GET", "/metrics/kinds", ({ q }) => ({ items: [[1, 41000], [7, 38200], [1059, 14100], [0, 5200], [6, 4900], [9735, 3900], [3, 2500], [10002, 1900], [30023, 210], [1984, 60], [5, 900], [34236, 44], [9, 1200]].map(([kind, n]) => ({ kind, count: Math.ceil(n * ladder(q).days) })) }), "dashboard.view"],
  ["GET", "/metrics/top-pubkeys", ({ q }) => ({ items: people.slice(0, Number(q.get("limit") ?? 10)).map((p, i) => ({ pubkey: p.pubkey, events: Math.ceil((900 / (i + 1)) * ladder(q).days), rejected: i % 4 === 2 ? 31 : 0, profile: p.profile })) }), "dashboard.view"],
  ["GET", "/metrics/rejections", ({ q }) => ({ items: [["restricted", "restricted: this relay is invite-only; redeem an invite code first", 2100], ["rate-limited", "rate-limited: too many events", 640], ["blocked", "blocked: content not allowed by relay policy", 212], ["invalid", "invalid: created_at is too far in the future", 48]].map(([code, reason, n]) => ({ code, reason, count: Math.ceil(n * ladder(q).days) })) }), "dashboard.view"],
  ["GET", "/metrics/geo", ({ q }) => ({ items: PLACES.map(([country, countryName, city, lat, lon, w]) => ({ country, countryName, city, lat, lon, connections: Math.ceil(w * w * 40 * ladder(q).days), events: Math.ceil(w * 900 * ladder(q).days) })) }), "dashboard.view"],
  ["GET", "/connections", () => ({ items: conns }), "connections.manage"],
  ["DELETE", "/connections/:id", ({ p }) => { conns = conns.filter((c) => c.id !== p.id); return { closed: 1 }; }, "connections.manage"],
  ["POST", "/connections/disconnect", ({ body }) => { const n = conns.length; conns = conns.filter((c) => c.ip !== body.ip); return { closed: n - conns.length }; }, "connections.manage"],

  ["GET", "/users", ({ q }) => {
    const s = (q.get("search") ?? "").toLowerCase();
    const key = { firstSeen: "firstSeenAt", eventCount: "eventCount" }[q.get("sort")] ?? "lastSeenAt";
    return page(people.filter((u) => (!q.get("status") || u.status === q.get("status")) && (!q.get("role") || u.role === q.get("role")) && (!q.get("tag") || u.tags.includes(q.get("tag"))) && (!q.get("allowed") || String(u.allowed) === q.get("allowed")) && (!s || JSON.stringify([u.pubkey, u.notes, u.tags, u.nip05Name, u.profile?.name]).toLowerCase().includes(s))).sort((a, b) => b[key] - a[key]), q);
  }, "users.view"],
  ["POST", "/users", ({ body }) => { const u = { ...people.at(-1), pubkey: body.pubkey, allowed: !!body.allowed, notes: body.notes ?? "", tags: [], profile: undefined, status: "active", role: null, eventCount: 0, firstSeenAt: now(), lastSeenAt: now() }; people.push(u); return u; }, "users.edit"],
  ["POST", "/users/bulk", ({ body }) => { const failed = []; let ok = 0; for (const pk of body.pubkeys) { const u = people.find((x) => x.pubkey === pk); if (!u || u.role === "owner") failed.push({ pubkey: pk, error: "can't change an owner" }); else { userAction[body.action](u, body); ok++; } } return { ok, failed }; }, "users.view"],
  ["GET", "/admins", () => ({ items: people.filter((u) => u.role) }), "users.view"],
  ["GET", "/users/:pk", ({ p }) => {
    const u = find(people, (x) => x.pubkey === p.pk);
    const kinds = new Map();
    const mine = events.filter((e) => e.pubkey === u.pubkey);
    mine.forEach((e) => kinds.set(e.kind, (kinds.get(e.kind) ?? 0) + 1));
    const own = blobs.filter((b) => b.owners.includes(u.pubkey));
    return { ...u, stats: { eventCount: mine.length, kinds: [...kinds].map(([kind, count]) => ({ kind, count })).sort((a, b) => b.count - a.count), blobCount: own.length, blobBytes: own.reduce((n, b) => n + b.size, 0), reportsAgainst: reports.filter((r) => r.targetPubkey === u.pubkey).length, reportsFiled: reports.filter((r) => r.reporter === u.pubkey).length } };
  }, "users.view"],
  ["PATCH", "/users/:pk", ({ p, body }) => Object.assign(find(people, (x) => x.pubkey === p.pk), body), "users.edit"],
  ["DELETE", "/users/:pk", ({ p }) => { userAction.delete(find(people, (x) => x.pubkey === p.pk)); return { deletedEvents: remove((e) => e.pubkey === p.pk), deletedMedia: 0, disconnected: 0 }; }, "users.delete"],
  ["PUT", "/users/:pk/role", ({ p, body }) => { let u = people.find((x) => x.pubkey === p.pk); if (!u) people.push((u = { ...people.at(-1), pubkey: p.pk, profile: undefined, tags: [], notes: "" })); u.role = body.role; return u; }, "admins.manage"],
  ["GET", "/users/:pk/events", ({ p, q }) => ({ items: events.filter((e) => e.pubkey === p.pk).slice(0, Number(q.get("limit") ?? 50)) }), "content.view"],
  ["POST", "/users/:pk/:what", ({ p, body }) => { userAction[p.what](find(people, (x) => x.pubkey === p.pk), body); log(`user.${p.what}`, p.pk); return { ok: true }; }, "users.ban"],

  ["POST", "/events/query", ({ body }) => ({ items: events.filter((e) => body.filters.some((f) => matches(f, e))).slice(0, body.limit ?? 100).map(eventView) }), "content.view"],
  ["POST", "/events/delete", ({ body }) => ({ deleted: remove((e) => body.ids?.includes(e.id) || body.filters?.some((f) => matches(f, e))) }), "content.delete"],
  ["GET", "/events/export", ({ q }) => ({ ndjson: events.filter((e) => JSON.parse(q.get("filters")).some((f) => matches(f, e))).map((e) => JSON.stringify(e)).join("\n") }), "content.export"],
  ["POST", "/events/import", ({ raw }) => { const n = raw.split("\n").filter(Boolean).length; return { imported: Math.max(0, n - 2), duplicates: Math.min(1, n), rejected: n > 1 ? 1 : 0, errors: n > 1 ? ["line 2: invalid signature"] : [] }; }, "content.import"],
  ["GET", "/events/bans", () => ({ items: bans }), "content.view"],
  ["POST", "/events/bans", ({ body }) => { bans.unshift({ id: body.id, reason: body.reason ?? "", by: ME, at: now(), byRole: ROLE }); return { ok: true }; }, "content.delete"],
  ["DELETE", "/events/bans/:id", ({ p }) => { bans = bans.filter((b) => b.id !== p.id); return { ok: true }; }, "content.delete"],
  ["GET", "/events/:id", ({ p }) => eventView(find(events, (e) => e.id === p.id)), "content.view"],
  ["DELETE", "/events/:id", ({ p }) => { bans.unshift({ id: p.id, reason: "", by: ME, at: now(), byRole: ROLE }); return { deleted: remove((e) => e.id === p.id) }; }, "content.delete"],

  ["GET", "/reports", ({ q }) => page(reports.filter((r) => (!q.get("status") || r.status === q.get("status")) && (!q.get("type") || r.type === q.get("type"))), q), "reports.view"],
  ["POST", "/reports/bulk-resolve", ({ body }) => { const l = reports.filter((r) => body.ids.includes(r.id)); l.forEach((r) => resolveReport(r, body)); return { ok: l.length, failed: [] }; }, "reports.resolve"],
  ["GET", "/reports/:id", ({ p }) => find(reports, (r) => r.id === p.id), "reports.view"],
  ["POST", "/reports/:id/resolve", ({ p, body }) => { const r = find(reports, (r) => r.id === p.id); resolveReport(r, body); return r; }, "reports.resolve"],

  ["GET", "/media", ({ q }) => { const t = q.get("type"); return page(blobs.filter((b) => (!q.get("status") || b.status === q.get("status")) && (!q.get("pubkey") || b.owners.includes(q.get("pubkey"))) && (!t || (t.endsWith("/*") ? b.type.startsWith(t.slice(0, -1)) : b.type === t))), q); }, "media.view"],
  ["GET", "/media/stats", () => { const m = {}; for (const b of blobs) { m[b.type] ??= { type: b.type, count: 0, bytes: 0 }; m[b.type].count++; m[b.type].bytes += b.size; } return { count: blobs.length, bytes: blobs.reduce((n, b) => n + b.size, 0), byType: Object.values(m), pending: blobs.filter((b) => b.status === "pending").length }; }, "media.view"],
  ["GET", "/media/blocklist", () => ({ items: blocklist }), "media.view"],
  ["POST", "/media/blocklist", ({ body }) => { blocklist.unshift({ sha256: body.sha256, reason: "", createdAt: now(), blockedBy: ME }); return { ok: true }; }, "media.moderate"],
  ["DELETE", "/media/blocklist/:sha", ({ p }) => { blocklist = blocklist.filter((b) => b.sha256 !== p.sha); return { ok: true }; }, "media.moderate"],
  ["POST", "/media/bulk", ({ body }) => { for (const s of body.sha256s) { const b = blobs.find((x) => x.sha256 === s); if (body.action === "delete") blobs.splice(blobs.indexOf(b), 1); else b.status = body.action === "approve" ? "approved" : "blocked"; } return { ok: body.sha256s.length, failed: [] }; }, "media.moderate"],
  ["GET", "/media/:sha/raw", ({ p }) => { const b = find(blobs, (x) => x.sha256 === p.sha); const h = parseInt(p.sha.slice(0, 4), 16) % 360; return b.type.startsWith("image") || b.type.startsWith("video") ? { svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 300" width="400" height="300"><rect width="400" height="300" fill="hsl(${h} 35% 72%)"/><path d="M0 ${150 + (h % 60)}q100-70 200 0t200 0v200H0z" fill="hsl(${h} 38% 45%)"/><circle cx="${60 + h}" cy="70" r="26" fill="hsl(${h} 60% 88%)"/></svg>` } : { svg: "<svg xmlns='http://www.w3.org/2000/svg'/>" }; }, "media.view"],
  ["POST", "/media/:sha/status", ({ p, body }) => { find(blobs, (x) => x.sha256 === p.sha).status = body.status; return { ok: true }; }, "media.moderate"],
  ["DELETE", "/media/:sha", ({ p, q }) => { blobs.splice(blobs.findIndex((b) => b.sha256 === p.sha), 1); if (q.get("block") === "true") blocklist.unshift({ sha256: p.sha, reason: "Deleted by staff", createdAt: now(), blockedBy: ME }); return { ok: true }; }, "media.moderate"],

  ["GET", "/groups", () => ({ items: groups.map(({ memberList, ...g }) => g) }), "groups.view"],
  ["GET", "/groups/:id", ({ p }) => find(groups, (g) => g.id === p.id), "groups.view"],
  ["POST", "/groups", ({ body }) => { const g = { about: "", picture: "", ...body, id: body.id || randomBytes(8).toString("hex"), members: 1, admins: [body.admin], createdAt: now(), memberList: [{ pubkey: body.admin, roles: ["admin"] }] }; groups.push(g); return g; }, "groups.manage"],
  ["PATCH", "/groups/:id", ({ p, body }) => Object.assign(find(groups, (g) => g.id === p.id), body), "groups.manage"],
  ["PUT", "/groups/:id/members/:pk", ({ p, body }) => { const g = find(groups, (x) => x.id === p.id); g.memberList = [...(g.memberList ?? []).filter((m) => m.pubkey !== p.pk), { pubkey: p.pk, roles: body.roles }]; g.members = g.memberList.length; return g; }, "groups.manage"],
  ["DELETE", "/groups/:id/members/:pk", ({ p }) => { const g = find(groups, (x) => x.id === p.id); g.memberList = (g.memberList ?? []).filter((m) => m.pubkey !== p.pk); g.members = g.memberList.length; return g; }, "groups.manage"],
  ["DELETE", "/groups/:id", ({ p }) => { groups = groups.filter((g) => g.id !== p.id); return { ok: true }; }, "groups.manage"],
  ["GET", "/invites", () => ({ items: invites }), "invites.manage"],
  ["POST", "/invites", ({ body }) => { const items = Array.from({ length: body.count ?? 1 }, () => invite({ maxUses: body.maxUses ?? 1, expiresAt: body.expiresAt ?? null, note: body.note ?? "" })); invites.unshift(...items); return { items }; }, "invites.manage"],
  ["DELETE", "/invites/:code", ({ p }) => { invites = invites.filter((i) => i.code !== p.code); return { ok: true }; }, "invites.manage"],
  ["GET", "/ip-rules", () => ({ items: ipRules }), "ip.manage"],
  ["POST", "/ip-rules", ({ body }) => { if (body.action === "allow" && Number(body.cidr.split("/")[1] ?? 32) < 16 && !body.confirmBroad) throw new Fail(400, "this allow rule covers a very wide range", "broad_allow_rule"); const r = { cidr: body.cidr, action: body.action, reason: body.reason ?? "", createdAt: now() }; ipRules = [r, ...ipRules.filter((x) => x.cidr !== r.cidr)]; return r; }, "ip.manage"],
  ["DELETE", "/ip-rules/:cidr", ({ p }) => { ipRules = ipRules.filter((r) => r.cidr !== p.cidr); return { ok: true }; }, "ip.manage"],

  ["GET", "/settings", () => ({ settings }), "settings.view"],
  ["PATCH", "/settings", ({ body }) => { for (const [k, v] of Object.entries(body)) { if (!settings[k]) throw new Fail(400, `unknown field \`${k}\``, "validation"); Object.assign(settings[k], v); } log("settings.update", null, body); return { settings }; }, "settings.edit"],
  ["PUT", "/users/:pk/mcp", ({ p, body }) => { const u = find(people, (x) => x.pubkey === p.pk); u.mcp = body.enabled; if (!u.mcp) agents = agents.filter((a) => a.pubkey !== p.pk); return u; }, "admins.manage"],
  ["GET", "/agents/request", () => ({ name: "Claude", host: "claude.ai", local: false, site: null, enabled: !!people[0].mcp })],
  ["POST", "/agents/answer", () => ({ location: "/admin/agents" })],
  ["POST", "/agents/keys", ({ body }) => { const a = agent(body.name, "key", ME, body.access === "write", body.sensitive, null); agents.unshift(a); return { key: `bhk_${a.id}_${hex(a.id)}`, item: a }; }],
  ["GET", "/agents", ({ q }) => ({ enabled: !!people[0].mcp, url: "https://relay.example.com/mcp", items: agents.filter((a) => q.get("all") || a.pubkey === ME) })],
  ["DELETE", "/agents/:id", ({ p }) => { agents = agents.filter((a) => a.id !== p.id); return { ok: true }; }],
  ["GET", "/database", () => databaseView(), "admins.manage"],
  ["POST", "/database/test", ({ body }) => ({ ok: true, ms: 4, server: "PostgreSQL 17.2", tls: "verified", holds: body.schema === "other" ? { own: false, relay: "npub1other", events: 51_200, busy: false } : null }), "admins.manage"],
  ["PUT", "/database", moveDatabase, "admins.manage"],
  ["POST", "/database/stop", () => { db.move.running = false; return db; }, "admins.manage"],
  ["GET", "/storage", () => storageView(), "admins.manage"],
  ["POST", "/storage/test", () => ({ ok: true, ms: 48 }), "admins.manage"],
  ["PUT", "/storage", ({ body }) => { const { secretAccessKey, ...main } = body.storage; store.old = store.main; store.main = { ...main, ...(main.kind === "s3" && { secretSet: true }) }; store.move = { running: body.move, done: 0, total: blobs.length, bytes: 0, failed: 0, error: null }; return storageView(); }, "admins.manage"],
  ["POST", "/storage/move", () => { store.move = { running: true, done: 0, total: blobs.length, bytes: 0, failed: 0, error: null }; return storageView(); }, "admins.manage"],
  ["POST", "/storage/stop", () => { store.move.running = false; return storageView(); }, "admins.manage"],
  ["GET", "/server", () => server, "admins.manage"],
  ["PATCH", "/server", ({ body }) => { const { blossom, metricsToken, ...v } = body.values; for (const [k, x] of Object.entries({ ...v, ...Object.fromEntries(Object.entries(blossom ?? {}).map(([k, x]) => [`blossom.${k}`, x])) })) { server.changed = server.changed.filter((c) => c !== k); if (x === null) continue; server.changed.push(k); const [a, b] = k.split("."); if (b) server.values[a][b] = x; else server.values[a] = x; } if (metricsToken !== undefined) server.metricsTokenSet = metricsToken !== null; return server; }, "admins.manage"],
  ["PUT", "/server/geoip", () => { server.geoip = { enabled: true, uploaded: true, built: START, type: "DBIP-City-Lite" }; return server; }, "admins.manage"],
  ["DELETE", "/server/geoip", () => { server.geoip = { enabled: false, uploaded: false, built: null, type: null }; return server; }, "admins.manage"],
  ["GET", "/server/log", () => ({ items: [["warn", "[blossom] deleting 0f3a… failed, will retry: S3 503"], ["info", "[retention] deleted 1204 events"], ["info", "[server] listening on 0.0.0.0:8000"]].map(([level, text], i) => ({ at: (START - i * 500) * 1000, level, text })) }), "admins.manage"],
  ["POST", "/server/run", ({ body }) => (body.task === "retention" ? { deleted: 12 } : { ok: true }), "admins.manage"],
  ["GET", "/server/backups", () => daily, "admins.manage"],
  ["PUT", "/server/backups", ({ body }) => { const { s3, passphrase, currentPassword, ...v } = body; Object.assign(daily, v); if (s3) { const { secretAccessKey, ...r } = s3; daily.s3 = { ...r, secretSet: true }; } if (passphrase) daily.passphraseSet = true; return daily; }, "admins.manage"],
  ["POST", "/server/backups", () => { daily.items.unshift({ key: `b${now()}`, size: 21e6, at: now() }); return daily; }, "admins.manage"],
  ["GET", "/server/backup", () => backup(), "admins.manage"],
  ["POST", "/server/backup", () => { bk = { id: "00", running: true, done: 0, total: 52e6, size: null, error: null }; return backup(); }, "admins.manage"],
  ["POST", "/server/restore", () => ({ id: "00" }), "admins.manage"],
  ["PUT", "/server/restore/:id", () => ({ notes: ["70 uploaded files aren't in the backup. Copy everything in /srv/blobs on the old server to /var/lib/beamhop/blobs on this one; until then uploads can't be opened."] }), "admins.manage"],
  ["DELETE", "/server/restore", () => { server.beforeRestore = false; return server; }, "admins.manage"],
  ["GET", "/server/backup/:id", () => ({ ndjson: "" }), "admins.manage"],
  ["PUT", "/plugins/:name", ({ p }) => { const x = plugins.find((y) => y.name === p.name); if (!x) plugins.push({ name: p.name, version: "1.0.0", description: "Just installed", enabled: false, status: "disabled", uploaded: true }); return { items: plugins }; }, "plugins.manage"],
  ["DELETE", "/plugins/:name", ({ p }) => { plugins.splice(plugins.findIndex((x) => x.name === p.name), 1); return { items: plugins }; }, "plugins.manage"],
  ["GET", "/plugins", () => ({ items: plugins }), "plugins.view"],
  ["POST", "/plugins/:name/:what", ({ p }) => { const x = find(plugins, (y) => y.name === p.name); x.enabled = p.what === "enable"; x.status = x.enabled ? "running" : "disabled"; delete x.error; return x; }, "plugins.manage"],
  ["GET", "/plugins/:name/settings", ({ p }) => ({ values: pluginValues[p.name] ?? {}, schema: find(plugins, (y) => y.name === p.name).settingsSchema ?? {} }), "plugins.view"],
  ["PATCH", "/plugins/:name/settings", ({ p, body }) => ({ values: (pluginValues[p.name] = { ...pluginValues[p.name], ...body.values }) }), "plugins.manage"],
  ["GET", "/audit", ({ q }) => ({ items: audit.filter((e) => (!q.get("before") || e.id < Number(q.get("before"))) && ["actor", "action", "target"].every((k) => !q.get(k) || e[k] === q.get(k))).slice(0, Number(q.get("limit") ?? 50)) }), "audit.view"],
  ["GET", "/push/vapid", () => ({ publicKey: "BEl62iUYgUivxIkv69yViEuiBIa-Ib9-SkvMeAtA3LFgDzkrxZJjSgSnfckjBJuBkr3qBUYIHBQFLXYp5Nksh8U" })],
  ["POST", "/push/subscribe", ({ body }) => ({ ok: true, topics: body.topics })],
  ["POST", "/push/test", () => ({ sent: 1, devices: 1, error: null })],
  ["POST", "/push/unsubscribe", () => ({ ok: true, removed: true })],
];
function route(method, path) {
  const b = path.split("/");
  for (const [m, pattern, fn, perm] of routes) {
    const a = pattern.split("/");
    if (m !== method || a.length !== b.length) continue;
    const p = {};
    if (a.every((x, i) => (x[0] === ":" ? (p[x.slice(1)] = decodeURIComponent(b[i])) : x === b[i]))) return { fn, perm, p };
  }
}

// ---------------------------------------------------------------- server
const MIME = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2", ".webmanifest": "application/manifest+json", ".txt": "text/plain" };
function file(res, path) {
  let f = normalize(join(DIST, path));
  if (!f.startsWith(DIST) || !existsSync(f) || statSync(f).isDirectory()) f = join(DIST, "index.html");
  if (!existsSync(f)) return res.writeHead(500).end("Build the panel first: bun run build");
  res.writeHead(200, { "Content-Type": MIME[extname(f)] ?? "application/octet-stream", "Content-Security-Policy": CSP, "X-Content-Type-Options": "nosniff", "Referrer-Policy": "same-origin", "Cache-Control": f.includes("/assets/") ? "public, max-age=31536000, immutable" : "no-cache" });
  res.end(readFileSync(f));
}
createServer(async (req, res) => {
  const url = new URL(req.url, ORIGIN);
  if (!url.pathname.startsWith("/admin/api/")) {
    if (url.pathname === "/admin" || url.pathname === "/") return res.writeHead(302, { Location: "/admin/" }).end();
    return file(res, decodeURIComponent(url.pathname.replace(/^\/admin/, "")));
  }
  const path = url.pathname.slice("/admin/api".length);
  const json = (status, v, headers = {}) => res.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store", ...headers }).end(JSON.stringify(v ?? { ok: true }));
  try {
    const signedIn = /bh_session=1/.test(req.headers.cookie ?? "");
    if (!signedIn && !/^\/auth\/(challenge|nostr|password|passkey\/login\/\w+)$/.test(path)) throw new Fail(401, "not signed in", "unauthorized");
    if (req.method !== "GET" && req.headers["x-requested-with"] !== "beamhop") throw new Fail(403, "CSRF check failed (send X-Requested-With: beamhop)", "csrf");
    if (path === "/stream") {
      res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" });
      const kinds = url.searchParams.get("kinds");
      const s = { events: url.searchParams.get("events") === "1", kinds: kinds && new Set(kinds.split(",").map(Number)), send: (n, d) => res.write(`event: ${n}\ndata: ${JSON.stringify(d)}\n\n`) };
      streams.add(s);
      for (let i = 0; i < (process.env.FILL ? 90 : 1); i++) s.send("snapshot", snapshot());
      return req.on("close", () => streams.delete(s));
    }
    let raw = "";
    for await (const c of req) raw += c;
    const r = route(req.method, path);
    if (!r) throw new Fail(404, `no route ${req.method} ${path}`, "not_found");
    if (r.perm) need(r.perm);
    const body = raw && req.headers["content-type"]?.includes("application/json") ? JSON.parse(raw) : {};
    const out = r.fn({ q: url.searchParams, body, raw, p: r.p });
    if (out?.login) return json(200, { me: me() }, { "Set-Cookie": "bh_session=1; Path=/admin; HttpOnly; SameSite=Strict" });
    if (out?.logout) return json(200, { ok: true }, { "Set-Cookie": "bh_session=; Path=/admin; Max-Age=0" });
    if (out?.svg) return res.writeHead(200, { "Content-Type": "image/svg+xml", "Content-Security-Policy": "default-src 'none'; sandbox" }).end(out.svg);
    if (out?.ndjson !== undefined) return res.writeHead(200, { "Content-Type": "application/x-ndjson" }).end(out.ndjson);
    json(200, out);
  } catch (e) {
    if (!(e instanceof Fail)) console.error(req.method, path, e);
    json(e.status ?? 500, { error: e.message, code: e.code });
  }
}).listen(PORT, () => console.log(`${ORIGIN}/admin/ as ${ROLE}`));
