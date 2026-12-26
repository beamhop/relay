import type { JsonSchema } from "./types";

export type Values = Record<string, any>;
export interface Field {
  key: string; label: string; hint?: string; placeholder?: string;
  type: "text" | "long" | "url" | "secret" | "number" | "bytes" | "switch" | "select" | "radio" | "checks" | "kinds" | "numbers" | "list" | "pubkey" | "pubkeys" | "group" | "json";
  options?: { value: unknown; label: string; hint?: string }[];
  min?: number; max?: number; step?: number | "any"; unit?: string;
  /** may be left empty (stored as null, or left out for a plugin's setting) */
  optional?: boolean; empty?: null; fallback?: unknown; fields?: Field[];
  /** what a list entry must look like */
  pattern?: RegExp;
}

const words = (k: string) => k.replace(/([a-z\d])([A-Z])/g, "$1 $2").replace(/[_-]+/g, " ").toLowerCase().replace(/^./, (c) => c.toUpperCase());

/** The form for a plugin's settings, from its JSON Schema. Anything unusual is edited as JSON. */
export function schemaFields(schema: JsonSchema): Field[] {
  const defs = schema.$defs ?? schema.definitions ?? {};
  const resolve = (raw: JsonSchema, depth = 0): { s: JsonSchema; nullable: boolean } => {
    if (raw.$ref && depth < 8) {
      const { $ref, ...rest } = raw;
      return resolve({ ...defs[$ref.split("/").pop()!], ...rest }, depth + 1);
    }
    const { anyOf, oneOf, ...rest } = raw;
    const union = anyOf ?? oneOf;
    if (union) {
      const real = union.map((u) => resolve(u, depth + 1).s).filter((u) => u.type !== "null");
      const nullable = real.length < union.length;
      if (real.length === 1) return { s: { ...real[0], ...rest }, nullable };
      if (real.length && real.every((u) => u.const !== undefined)) return { s: { ...rest, enum: real.map((u) => u.const) }, nullable };
      return { s: rest, nullable };
    }
    if (Array.isArray(raw.type)) {
      const types = raw.type.filter((t) => t !== "null");
      return { s: { ...raw, type: types.length === 1 ? types[0] : undefined }, nullable: types.length < raw.type.length };
    }
    return { s: raw, nullable: false };
  };
  const one = (key: string, raw: JsonSchema, required: boolean): Field => {
    const { s, nullable } = resolve(raw);
    const base = { key, label: s.title ?? words(key), hint: s.description, fallback: s.default, optional: !required || nullable, ...(nullable && { empty: null }) };
    const options = (l: unknown[]) => l.map((value) => ({ value, label: String(value) }));
    if (s.enum) return { ...base, type: "select", options: options(s.enum) };
    if (s.type === "boolean") return { ...base, type: "switch" };
    if (s.type === "integer" || s.type === "number") return { ...base, type: "number", min: s.minimum, max: s.maximum, step: s.type === "integer" ? 1 : "any" };
    if (s.type === "string") {
      const secret = s.writeOnly || s.format === "password" || /secret|password|token|api_?key|private_?key/i.test(key);
      const long = (s.maxLength ?? 0) > 200 || s.format === "textarea" || /description|template|message|text$/i.test(key);
      return { ...base, type: secret ? "secret" : long ? "long" : s.format === "uri" || s.format === "url" ? "url" : "text" };
    }
    if (s.type === "array" && s.items) {
      const { s: it } = resolve(s.items);
      if (it.enum) return { ...base, type: "checks", options: options(it.enum) };
      if (it.type === "string") return { ...base, type: "list" };
      if (it.type === "integer" || it.type === "number") return { ...base, type: /kinds?$/i.test(key) ? "kinds" : "numbers" };
    }
    if (s.type === "object" && s.properties) return { ...base, type: "group", fields: all(s) };
    return { ...base, type: "json" };
  };
  const all = (s: JsonSchema) => Object.entries(s.properties ?? {}).map(([k, v]) => one(k, v, !!s.required?.includes(k)));
  return all(resolve(schema).s);
}
