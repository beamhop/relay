import jsQR from "jsqr";
import { schnorr } from "@noble/secp256k1";
import { describe, expect, it } from "vitest";
import { schemaFields } from "../src/lib/fields";
import { bytes, duration, short } from "../src/lib/format";
import { cidrKey, coverage, validCidr } from "../src/lib/ip";
import { linkify, mediaKind, safeUrl } from "../src/lib/media";
import { bech32Decode, bech32Encode, cleanFilter, fromHex, nevent, npub, parseEventId, parseFilters, parsePubkey } from "../src/lib/nostr";
import { qr } from "../src/lib/qr";
import { below, match } from "../src/lib/router.svelte";
import { eventId, parseSecret, sign } from "../src/lib/sign";

const HEX = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
const NPUB = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";

describe("NIP-19", () => {
  it("encodes and decodes the spec's examples", () => {
    expect(npub(HEX)).toBe(NPUB);
    expect(parsePubkey(` nostr:${NPUB} `)).toBe(HEX);
    expect(parsePubkey("nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p")).toBe(
      "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d",
    );
  });
  it("refuses damaged and foreign strings", () => {
    expect(parsePubkey(NPUB.replace("10e", "10f"))).toBeUndefined();
    expect(parseEventId(NPUB)).toBeUndefined();
    expect(bech32Decode("npub1")).toBeNull();
    expect(parsePubkey("alice")).toBeUndefined();
  });
  it("round-trips an nevent", () => {
    expect(parseEventId(nevent({ id: HEX, pubkey: HEX, kind: 30023 }))).toBe(HEX);
  });
});

describe("signing", () => {
  const secret = parseSecret("nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5")!;
  it("reads nsec and hex keys only", () => {
    expect(npubOf(secret)).toBe(HEX);
    expect(parseSecret(NPUB)).toBeNull();
    expect(parseSecret("ab")).toBeNull();
    expect(parseSecret(bech32Encode("nsec", fromHex(HEX).slice(0, 31)))).toBeNull();
  });
  const npubOf = (s: Uint8Array) => sign({ kind: 1, created_at: 1, tags: [], content: "" }, s).pubkey;
  it("produces a valid event", () => {
    const e = sign({ kind: 27235, created_at: 1700000000, tags: [["u", "https://relay.example/admin/api/auth/nostr"], ["method", "POST"]], content: "é \"\n" }, secret);
    expect(e.id).toBe(eventId(e));
    expect(schnorr.verify(fromHex(e.sig), fromHex(e.id), fromHex(e.pubkey))).toBe(true);
  });
});

describe("filters", () => {
  it("drops fields of the wrong type", () => {
    expect(cleanFilter({ kinds: [1, "2", -1], authors: "x", "#t": ["a", 1], "#toolong": ["a"], since: 1.5, nope: 1 })).toEqual({ kinds: [1], "#t": ["a"] });
    expect(parseFilters("not json")).toEqual([{}]);
    expect(parseFilters("[]")).toEqual([{}]);
    expect(parseFilters('[{"kinds":[1]},{"kinds":[7]}]')).toHaveLength(2);
  });
});

describe("QR codes", () => {
  it.each([5, 60, 140, 300, 600])("can be read back (%i characters)", (n) => {
    const text = "otpauth://totp/é?".padEnd(n, "secret=ABC234&").slice(0, n);
    const code = qr(text);
    const scale = 4;
    const size = (code.length + 8) * scale;
    const px = new Uint8ClampedArray(size * size * 4).fill(255);
    code.forEach((row, y) => row.forEach((on, x) => {
      if (on) for (let dy = 0; dy < scale; dy++) for (let dx = 0; dx < scale; dx++) px.set([0, 0, 0, 255], (((y + 4) * scale + dy) * size + (x + 4) * scale + dx) * 4);
    }));
    expect(jsQR(px, size, size)?.data).toBe(text);
  });
  it("refuses what doesn't fit", () => expect(() => qr("x".repeat(700))).toThrow());
});

describe("router", () => {
  it("matches paths", () => {
    expect(match("/users/:pubkey", "/users/abc")).toEqual({ pubkey: "abc" });
    expect(match("/groups/:id", "/groups/a%2Fb")).toEqual({ id: "a/b" });
    expect(match("/groups/:id", "/groups/%")).toBeNull();
    expect(match("/users", "/users/abc")).toBeNull();
    expect(match("/", "/")).toEqual({});
    expect(below("/admin/")).toBe("/");
    expect(below("/admin/users/")).toBe("/users");
  });
});

describe("text", () => {
  it("finds links without their punctuation and never cuts one", () => {
    expect(linkify("see https://x.y/a.png. ok").parts).toEqual([{ text: "see " }, { url: "https://x.y/a.png" }, { text: ". ok" }]);
    expect(linkify("ab https://x.y/abcdef gh", 6)).toEqual({ parts: [{ text: "ab " }, { url: "https://x.y/abcdef" }], cut: true });
    expect(mediaKind("https://x.y/a.JPG?w=1")).toBe("image");
    expect(safeUrl("javascript:alert(1)")).toBeUndefined();
  });
  it("formats numbers", () => {
    expect([short(1234), short(12_900), bytes(1536), bytes(0), duration(93_600)]).toEqual(["1,234", "12.9K", "1.5 KB", "0 B", "1 d 2 h"]);
  });
});

describe("plugin settings", () => {
  it("turns a JSON Schema into fields", () => {
    const f = schemaFields({
      type: "object", required: ["mode"], $defs: { M: { enum: ["a", "b"] } },
      properties: {
        mode: { $ref: "#/$defs/M", description: "x" }, maxPosts: { type: ["integer", "null"], minimum: 1 }, apiKey: { type: "string" },
        kinds: { type: "array", items: { type: "integer" } }, nested: { type: "object", properties: { on: { type: "boolean", default: true } } },
        either: { anyOf: [{ type: "string" }, { type: "number" }] }, maybe: { anyOf: [{ type: "string" }, { type: "null" }] },
      },
    });
    expect(f.map((x) => [x.label, x.type, !!x.optional])).toEqual([
      ["Mode", "select", false], ["Max posts", "number", true], ["Api key", "secret", true], ["Kinds", "kinds", true], ["Nested", "group", true], ["Either", "json", true], ["Maybe", "text", true],
    ]);
    expect(f[4].fields?.[0]).toMatchObject({ type: "switch", fallback: true });
    expect(f[1].empty).toBeNull();
  });
});

describe("IP rules", () => {
  it("validates and compares ranges", () => {
    for (const s of ["1.2.3.4", "10.0.0.0/8", "2001:db8::/32", "::1"]) expect(validCidr(s), s).toBe(true);
    for (const s of ["1.2.3", "1.2.3.4/33", "2001:db8::/129", "x", "::1/", "1.2.3.4/8/8", ""]) expect(validCidr(s), s).toBe(false);
    expect(cidrKey("2001:DB8:0::1/128")).toBe(cidrKey("2001:db8::1"));
    expect(cidrKey("1.2.3.4/32")).toBe(cidrKey("1.2.3.4"));
    expect(coverage("10.0.0.0/8")).toBe("about 16.8 million addresses");
    expect(coverage("1.2.3.0/24")).toBe("256 addresses");
  });
});
