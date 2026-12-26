/** Something hex-like made from a group id, so groups without a picture get their own flag. */
export const groupKey = (id: string) =>
  [1, 2, 3].map((n) => ([...`${n}${id}`].reduce((h, c) => Math.imul(h ^ c.charCodeAt(0), 0x01000193), 0x811c9dc5) >>> 8).toString(16).padStart(6, "0")).join("");
