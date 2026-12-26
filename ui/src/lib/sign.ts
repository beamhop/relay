/** Signs the login event with a private key typed by the user. Loaded only when that way of signing in is used. */
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";
import * as secp from "@noble/secp256k1";
import { bech32Decode, fromHex, isHex, toHex } from "./nostr";
import type { NostrEvent } from "./types";

// WebCrypto is missing on plain http (a relay on the local network), so hash in JS
secp.hashes.sha256 = sha256;
secp.hashes.hmacSha256 = (key, msg) => hmac(sha256, key, msg);

export type Template = Pick<NostrEvent, "kind" | "created_at" | "tags" | "content">;

export function parseSecret(input: string): Uint8Array | null {
  const s = input.trim().replace(/^nostr:/i, "");
  if (isHex(s)) return fromHex(s);
  const d = bech32Decode(s);
  return d?.hrp === "nsec" && d.bytes.length === 32 ? d.bytes : null;
}
export function eventId(e: Template & { pubkey: string }): string {
  return toHex(sha256(new TextEncoder().encode(JSON.stringify([0, e.pubkey, e.created_at, e.kind, e.tags, e.content]))));
}
export function sign(t: Template, secret: Uint8Array): NostrEvent {
  const pubkey = toHex(secp.schnorr.getPublicKey(secret));
  const id = eventId({ ...t, pubkey });
  return { ...t, pubkey, id, sig: toHex(secp.schnorr.sign(fromHex(id), secret)) };
}
