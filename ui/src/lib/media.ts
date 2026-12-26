/**
 * Which media from Nostr data the panel may fetch. Every remote fetch shows the host the admin's address and when
 * they looked, and whoever posted it chose that host: only this relay's own media loads without the opt-in.
 */
export function safeUrl(u: unknown): string | undefined {
  try {
    const p = new URL(u as string);
    return p.protocol === "https:" || p.protocol === "http:" ? p.href : undefined;
  } catch {
    return undefined;
  }
}
export function isOwn(url: string, publicUrl?: string): boolean {
  const own = [globalThis.location?.origin];
  try {
    if (publicUrl) own.push(new URL(publicUrl).origin);
  } catch {
    /* a relay without a valid public URL */
  }
  return own.includes(new URL(url).origin);
}

export type Part = { text: string } | { url: string };
// a trailing ".,;:!?)]}'" is the sentence's, not the link's
const URL_RE = /(https?:\/\/[^\s<>"]*[^\s<>".,;:!?)\]}'])/g;
/** Splits text into plain parts and links, cut after about `limit` characters but never inside a link. */
export function linkify(text: string, limit = Infinity): { parts: Part[]; cut: boolean } {
  let end = limit;
  for (const m of text.matchAll(URL_RE)) if (m.index < end && m.index + m[0].length > end) end = m.index + m[0].length;
  const parts = text.slice(0, end).split(URL_RE).map((p, i): Part => (i % 2 ? { url: p } : { text: p }));
  return { parts: parts.filter((p) => "url" in p || p.text), cut: text.length > end };
}
export const mediaKind = (url: string) => (/\.(png|jpe?g|gif|webp|avif|svg)([?#]|$)/i.test(url) ? "image" : /\.(mp4|webm|mov|m4v)([?#]|$)/i.test(url) ? "video" : undefined);
