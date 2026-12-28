/** The admin API's JSON, as this panel uses it. */
export interface NostrEvent { id: string; pubkey: string; created_at: number; kind: number; tags: string[][]; content: string; sig: string }
export type Filter = { ids?: string[]; authors?: string[]; kinds?: number[]; since?: number; until?: number; limit?: number; search?: string } & { [tag: `#${string}`]: string[] };
export type Role = "owner" | "admin" | "moderator" | "viewer";
export interface Paged<T> { items: T[]; total: number }
export interface Profile { name?: string; display_name?: string; picture?: string; about?: string; nip05?: string; banner?: string; website?: string }

export const PERMISSIONS = [
  "dashboard.view", "connections.manage", "users.view", "users.edit", "users.ban", "users.delete", "invites.manage", "ip.manage",
  "content.view", "content.private", "content.delete", "content.import", "content.export", "reports.view", "reports.resolve", "media.view", "media.moderate",
  "groups.view", "groups.manage", "settings.view", "settings.edit", "admins.manage", "plugins.view", "plugins.manage", "plugins.use", "audit.view",
] as const;
export type Permission = (typeof PERMISSIONS)[number];

export interface Me {
  pubkey: string; role: Role; permissions: Permission[]; hasPassword: boolean; hasTotp: boolean;
  passkeys: { id: string; name: string; createdAt: number; lastUsedAt: number | null }[];
  profile?: Profile;
}
export interface Session {
  id: string; method: "nostr" | "password" | "passkey" | "unknown"; createdAt: number; lastSeenAt: number; expiresAt: number;
  ip: string | null; userAgent: string | null; current: boolean;
}
export type UserStatus = "active" | "banned" | "muted";
export interface User {
  pubkey: string; mcp?: boolean; status: UserStatus; allowed: boolean; denied: boolean; role: Role | null; notes: string; tags: string[];
  rateLimit: { eventsPerMinute?: number | null; reqPerMinute?: number | null } | null;
  blossomQuota: number | null; nip05Name: string | null; invitedBy: string | null; banReason: string | null; allowReason?: string | null;
  firstSeenAt: number; lastSeenAt: number; eventCount: number; profile?: Profile;
}
export interface UserDetail extends User {
  stats: { eventCount: number; kinds: { kind: number; count: number }[]; blobCount: number; blobBytes: number; reportsAgainst: number; reportsFiled: number };
}
export type BulkUserAction = "ban" | "unban" | "mute" | "unmute" | "allow" | "disallow" | "deny" | "undeny" | "delete-events" | "delete" | "add-tag" | "remove-tag";
export interface BulkResult { ok: number; failed: { error: string }[]; remaining?: string[] }

export interface SystemInfo {
  name: string; version: string; uptimeSec: number; dbEngine: string; dbBytes: number; events: number; nips: number[]; relayPubkey: string;
  publicUrl: string; wsUrl: string; blossomEnabled: boolean; geoipEnabled: boolean; pushEnabled: boolean; searchEnabled: boolean;
  memoryRss: number; memoryPrivate: number; cpus: number;
}
export interface Snapshot {
  at: number; uptimeSec: number; connections: number; authedConnections: number; subscriptions: number;
  eventsInPerSec: number; eventsOutPerSec: number; reqPerSec: number; rejectedPerSec: number;
  totalEvents: number; dbBytes: number; mediaBytes: number; mediaCount: number;
  cpuPercent: number; memoryRss: number; memoryPrivate: number; writeQueue: number;
  reqLatencyP50: number; reqLatencyP95: number; reqLatencyP99: number;
}
export interface GeoPoint { country: string; countryName: string; city?: string; lat: number; lon: number; connections: number; events: number }
export interface Connection {
  id: string; ip: string; userAgent?: string; authedPubkeys: string[]; subscriptions: number;
  /** epoch milliseconds */
  connectedAt: number; messagesIn: number; messagesOut: number; geo?: { country: string; city?: string };
}
export interface StreamedEvent { event: NostrEvent; status: "accepted" | "rejected"; reason?: string; ip?: string; country?: string }
export interface Alert { level: "info" | "warning" | "critical"; title: string; message: string; url?: string }

export interface EventView { event: NostrEvent; author?: Profile; reports: number }
export interface EventBan { id: string; reason: string; by: string; at: number; byRole: Role | null }
export interface ImportResult { imported: number; duplicates: number; rejected: number; errors: string[] }

export type ReportStatus = "open" | "resolved" | "dismissed";
export type ReportAction = "dismiss" | "delete-event" | "ban-user" | "delete-and-ban" | "delete-media";
export interface Report {
  id: string; report: NostrEvent; reporter: string; reporterProfile?: Profile; targetPubkey: string; targetProfile?: Profile;
  claimedPubkey?: string; claimedProfile?: Profile; targetEventId?: string; targetEvent?: NostrEvent; targetBlob?: string;
  type: string; status: ReportStatus; resolution?: { action: string; by: string; at: number; note?: string }; relatedCount: number;
}

export type BlobStatus = "approved" | "pending" | "blocked";
export interface Blob {
  sha256: string; size: number; type: string; owners: string[]; createdAt: number; status: BlobStatus; moderatedBy?: string | null;
  hasThumbnail: boolean; url: string; thumbnailUrl?: string;
}
export interface MediaStats { count: number; bytes: number; byType: { type: string; count: number; bytes: number }[]; pending: number }
export interface BlockedBlob { sha256: string; reason: string; createdAt: number; blockedBy?: string | null }

export interface Group {
  id: string; name: string; about: string; picture: string; private: boolean; closed: boolean; restricted?: boolean; hidden?: boolean;
  members: number; admins: string[]; createdAt: number; memberList?: { pubkey: string; roles: string[] }[];
}
export interface Invite { code: string; createdBy: string; createdAt: number; maxUses: number; uses: number; expiresAt: number | null; note: string; url: string }
export interface IpRule { cidr: string; action: "block" | "allow"; reason: string; createdAt: number }
export interface Plugin { name: string; version: string; description: string; enabled: boolean; status: "running" | "disabled" | "error"; error?: string; settingsSchema?: JsonSchema; uploaded?: boolean }
export interface AuditEntry { id: number; at: number; actor: string; action: string; target: string | null; details: Record<string, unknown>; ip: string | null }

export interface WordFilter { id: string; pattern: string; isRegex: boolean; kinds: number[]; action: "reject" | "shadow" | "report"; enabled: boolean }
export interface RetentionRule { id: string; enabled: boolean; kinds: number[] | null; maxAgeDays: number | null; maxPerPubkey: number | null; exemptPubkeys: string[] }
/** section → field → value; the settings page describes the fields (settings.ts) */
export type Settings = Record<string, Record<string, unknown>>;

export interface JsonSchema {
  type?: string | string[]; title?: string; description?: string; properties?: Record<string, JsonSchema>; required?: string[]; items?: JsonSchema;
  enum?: unknown[]; const?: unknown; default?: unknown; anyOf?: JsonSchema[]; oneOf?: JsonSchema[]; format?: string; minimum?: number; maximum?: number;
  maxLength?: number; writeOnly?: boolean; $ref?: string; $defs?: Record<string, JsonSchema>; definitions?: Record<string, JsonSchema>;
}

export interface DiskStorage { kind: "disk"; path: string }
export interface S3Storage { kind: "s3"; endpoint: string; region: string; bucket: string; accessKeyId: string; secretAccessKey?: string; secretSet?: boolean; publicUrl: string | null }
export type Storage = DiskStorage | S3Storage;
export interface StorageView {
  enabled: boolean; url: string; main: Storage; old: Storage | null; configured: Storage; files: number; bytes: number; freeBytes: number | null; defaultPath: string;
  move: { running: boolean; done: number; total: number; bytes: number; failed: number; error: string | null };
}
/** what a tested Postgres database holds */
export interface Holds { own: boolean; relay: string; events: number; busy: boolean }
export type Tls = "verified" | "unverified" | "none";
export interface DatabaseTest { ms: number; server: string; tls: Tls; holds: Holds | null }
export interface DatabaseView {
  engine: "lmdb" | "postgres"; events: number; bytes: number; builtin: { events: number; bytes: number };
  postgres: { url: string; schema: string; passwordSet: boolean; tls: Tls | null } | null;
  /** why the database in use can't be reached */
  trouble: string | null; copiedAt: number | null;
  move: { running: boolean; to: "postgres" | "builtin" | null; switch: boolean; phase: "comparing" | "merging" | "copying" | "indexing" | "finishing" | ""; done: number; total: number; startedAt: number; error: string | null };
}
export interface ServerView {
  /** this server's own address, whatever the panel says */
  url: string; events: number; beforeRestore: boolean;
  values: Record<string, any>; metricsTokenSet: boolean;
  /** keys set in the panel, such as "publicUrl" or "blossom.enabled"; the others come from the configuration */
  changed: string[];
  geoip: { enabled: boolean; uploaded: boolean; built: number | null; type: string | null };
  fixed: { host: string; port: number; dataDir: string; workers: number; queryThreads: number; dbMaxGib: number; shutdownTimeoutMs: number; owners: string[] };
}
export interface LogLine { at: number; level: "debug" | "info" | "warn" | "error"; text: string }

/** something that uses the relay for an admin, through MCP */
export interface Agent {
  id: string; pubkey: string; name: string; kind: "oauth" | "key"; host: string; write: boolean; sensitive: boolean;
  createdAt: number; lastUsedAt: number | null; lastIp: string | null; expiresAt: number | null;
}
export interface AgentsView { enabled: boolean; url: string; items: Agent[] }
/** an app asking for access; `site` is only known if the app hosts its own description */
export interface AgentRequest { name: string; host: string; local: boolean; site: string | null; enabled: boolean }
export interface BackupJob {
  id: string; running: boolean; done: number; total: number; size: number | null; error: string | null; url?: string | null;
  /** uploaded files aren't in a backup */
  left: { files: number; bytes: number; storage: "disk" | "s3" };
}
export interface DailyBackups {
  enabled: boolean; minute: number; keep: number; s3: { endpoint: string; region: string; bucket: string; accessKeyId: string; secretSet: boolean }; passphraseSet: boolean;
  items: { key: string; size: number; at: number }[]; error: string | null; triedAt: number | null; nextAt: number | null; progress: { running: boolean; done: number; total: number };
}
