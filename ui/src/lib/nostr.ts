import type { Filter, NostrEvent, Profile } from "./types";

// ---------------------------------------------------------------- NIP-19
const CHARS = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GEN = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
function polymod(v: number[]): number {
  let c = 1;
  for (const x of v) {
    const top = c >>> 25;
    c = ((c & 0x1ffffff) << 5) ^ x;
    for (let i = 0; i < 5; i++) if ((top >> i) & 1) c ^= GEN[i];
  }
  return c >>> 0;
}
const expand = (hrp: string) => [...[...hrp].map((c) => c.charCodeAt(0) >> 5), 0, ...[...hrp].map((c) => c.charCodeAt(0) & 31)];
function regroup(data: ArrayLike<number>, from: number, to: number, pad: boolean): number[] | null {
  let acc = 0;
  let bits = 0;
  const out: number[] = [];
  for (let i = 0; i < data.length; i++) {
    acc = ((acc << from) | data[i]) & 0xffff;
    bits += from;
    while (bits >= to) out.push((acc >> (bits -= to)) & ((1 << to) - 1));
  }
  if (pad) {
    if (bits) out.push((acc << (to - bits)) & ((1 << to) - 1));
  } else if (bits >= from || (acc << (to - bits)) & ((1 << to) - 1)) return null;
  return out;
}
export function bech32Encode(hrp: string, bytes: ArrayLike<number>): string {
  const data = regroup(bytes, 8, 5, true)!;
  const sum = polymod([...expand(hrp), ...data, 0, 0, 0, 0, 0, 0]) ^ 1;
  return `${hrp}1${[...data, ...[0, 1, 2, 3, 4, 5].map((i) => (sum >> (5 * (5 - i))) & 31)].map((d) => CHARS[d]).join("")}`;
}
export function bech32Decode(s: string): { hrp: string; bytes: Uint8Array } | null {
  if (s !== s.toLowerCase() && s !== s.toUpperCase()) return null;
  s = s.toLowerCase();
  const i = s.lastIndexOf("1");
  if (i < 1 || i + 7 > s.length || s.length > 5000) return null;
  const data = [...s.slice(i + 1)].map((c) => CHARS.indexOf(c));
  if (data.includes(-1) || polymod([...expand(s.slice(0, i)), ...data]) !== 1) return null;
  const bytes = regroup(data.slice(0, -6), 5, 8, false);
  return bytes && { hrp: s.slice(0, i), bytes: Uint8Array.from(bytes) };
}

export const toHex = (b: ArrayLike<number>) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
export const fromHex = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (x) => parseInt(x, 16));
export const isHex = (s: string) => /^[0-9a-f]{64}$/i.test(s);

/** A 32-byte value written as hex, or in one of the given NIP-19 forms (plain, or the first TLV record). */
function parse32(input: string, plain: string, tlv: string): string | undefined {
  const s = input.trim().replace(/^nostr:/i, "");
  if (isHex(s)) return s.toLowerCase();
  const d = bech32Decode(s);
  if (d?.hrp === plain && d.bytes.length === 32) return toHex(d.bytes);
  if (d?.hrp !== tlv) return undefined;
  for (let i = 0; i + 2 <= d.bytes.length; i += 2 + d.bytes[i + 1])
    if (d.bytes[i] === 0 && d.bytes[i + 1] === 32 && i + 34 <= d.bytes.length) return toHex(d.bytes.slice(i + 2, i + 34));
  return undefined;
}
export const parsePubkey = (s: string) => parse32(s, "npub", "nprofile");
export const parseEventId = (s: string) => parse32(s, "note", "nevent");
export const npub = (hex: string) => (isHex(hex) ? bech32Encode("npub", fromHex(hex)) : hex);
export function nevent(e: Pick<NostrEvent, "id" | "pubkey" | "kind">): string {
  const kind = [e.kind >>> 24, (e.kind >>> 16) & 255, (e.kind >>> 8) & 255, e.kind & 255];
  return bech32Encode("nevent", [0, 32, ...fromHex(e.id), 2, 32, ...fromHex(e.pubkey), 3, 4, ...kind]);
}
export const shortNpub = (hex: string) => {
  const n = npub(hex);
  return n.length > 20 ? `${n.slice(0, 10)}…${n.slice(-6)}` : n;
};
export const shortHex = (s = "", n = 8) => (s.length > 2 * n + 1 ? `${s.slice(0, n)}…${s.slice(-n)}` : s);
const text = (v: unknown) => (typeof v === "string" ? v.trim() : "");
export const profileName = (p?: Profile) => text(p?.display_name) || text(p?.name);
export const nameOf = (pubkey: string, p?: Profile) => profileName(p) || shortNpub(pubkey);

/** A kind 0 event's content; anything but strings is dropped. */
export function parseProfile(content: string): Profile {
  try {
    const o = JSON.parse(content) as Record<string, unknown>;
    return Object.fromEntries(Object.entries(o).filter(([, v]) => typeof v === "string")) as Profile;
  } catch {
    return {};
  }
}

/** One line that says what an event is about. */
export function gist(e: NostrEvent): string {
  if ([4, 13, 1059, 21059].includes(e.kind)) return "Encrypted";
  if (e.kind === 0) return profileName(parseProfile(e.content)) || "Without a name";
  if (e.kind === 3) return `${tagCount(e, "p")} accounts`;
  if (e.kind === 6 || e.kind === 16) return `Of ${shortHex(tag(e, "e"), 6)}`;
  return tag(e, "title") || e.content.slice(0, 300) || `${e.tags.length} tags, no text`;
}

// ---------------------------------------------------------------- filters
const strings = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : undefined);
const integer = (v: unknown) => (typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : undefined);
/** Keeps the fields of a filter that have the right type: filters arrive in links anyone can write. */
export function cleanFilter(v: unknown): Filter {
  const o = (v && typeof v === "object" && !Array.isArray(v) ? v : {}) as Record<string, unknown>;
  const f: Record<string, unknown> = {
    ids: strings(o.ids), authors: strings(o.authors), kinds: Array.isArray(o.kinds) ? o.kinds.filter((k) => integer(k) !== undefined) : undefined,
    since: integer(o.since), until: integer(o.until), limit: integer(o.limit), search: typeof o.search === "string" && o.search ? o.search : undefined,
  };
  for (const k of Object.keys(o)) if (/^#[a-zA-Z]$/.test(k)) f[k] = strings(o[k]);
  for (const k of Object.keys(f)) if (f[k] === undefined) delete f[k];
  return f as Filter;
}
export function parseFilters(raw: string | null | undefined): Filter[] {
  try {
    const v = JSON.parse(raw || "{}");
    return (Array.isArray(v) && v.length ? v : [v]).map(cleanFilter);
  } catch {
    return [{}];
  }
}
export const emptyFilter = (f: Filter) => Object.keys(f).every((k) => k === "limit");

// ---------------------------------------------------------------- kinds
const KINDS: Record<number, string> = {
  0: "Profile", 1: "Note", 3: "Follow list", 4: "Encrypted DM", 5: "Deletion request", 6: "Repost", 7: "Reaction", 8: "Badge award", 9: "Group chat",
  10: "Group reply", 11: "Thread", 12: "Group thread reply", 13: "Seal", 14: "Private message", 16: "Generic repost", 17: "Website reaction", 20: "Picture",
  21: "Video", 22: "Short video", 40: "Channel", 41: "Channel info", 42: "Channel message", 62: "Request to vanish", 1018: "Poll response",
  1040: "Timestamp proof", 1059: "Gift wrap", 1063: "File info", 1068: "Poll", 1111: "Comment", 1311: "Live chat", 1984: "Report", 1985: "Label",
  4550: "Community approval", 7000: "Job feedback", 9000: "Group: add user", 9001: "Group: remove user", 9002: "Group: edit info", 9005: "Group: delete event",
  9007: "Group: create", 9008: "Group: delete", 9009: "Group: create invite", 9021: "Group: join request", 9022: "Group: leave request", 9041: "Zap goal",
  9734: "Zap request", 9735: "Zap", 9802: "Highlight", 10000: "Mute list", 10001: "Pins", 10002: "Relay list", 10003: "Bookmarks", 10006: "Blocked relays",
  10007: "Search relays", 10009: "Groups list", 10015: "Interests", 10030: "Emoji list", 10050: "DM relays", 10063: "Media servers", 13194: "Wallet info",
  21059: "Ephemeral gift wrap", 22242: "Relay login", 23194: "Wallet request", 23195: "Wallet response", 24133: "Remote signing", 24242: "Media auth",
  27235: "HTTP auth", 30000: "Follow set", 30001: "List", 30002: "Relay set", 30003: "Bookmark set", 30008: "Profile badges", 30009: "Badge definition",
  30017: "Stall", 30018: "Product", 30023: "Article", 30024: "Draft article", 30078: "App data", 30311: "Live event", 30315: "User status", 30402: "Classified ad",
  30617: "Code repository", 31922: "Date event", 31923: "Time event", 31924: "Calendar", 31989: "App recommendation", 31990: "App info", 34550: "Community",
  39000: "Group info", 39001: "Group admins", 39002: "Group members", 39003: "Group roles",
};
export const kindName = (k: number) => KINDS[k] ?? `Kind ${k}`;
export const kindLabel = (k: number) => (KINDS[k] ? `${KINDS[k]} (${k})` : `Kind ${k}`);
export const tag = (e: NostrEvent, name: string) => e.tags.find((t) => t[0] === name)?.[1];
export const tagCount = (e: NostrEvent, name: string) => e.tags.filter((t) => t[0] === name).length;
