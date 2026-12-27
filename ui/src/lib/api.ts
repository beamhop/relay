export const API = "/admin/api";

export class ApiError extends Error {
  constructor(public status: number, message: string, public code?: string) {
    super(message);
  }
}
export type Query = Record<string, string | number | boolean | null | undefined>;

export function qs(q: Query = {}): string {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== null && v !== "") p.set(k, String(v));
  const s = p.toString();
  return s && `?${s}`;
}

let onSignedOut = () => {};
/** Called when the session has ended (a 401 from anything but the sign-in routes). */
export const whenSignedOut = (fn: () => void) => void (onSignedOut = fn);

/** Throws the API's error for a response that isn't 2xx. */
export function failure(status: number, body: string, path: string): ApiError {
  let e: { error?: string; code?: string } = {};
  try {
    e = JSON.parse(body) ?? {};
  } catch {
    /* not JSON: a proxy's error page */
  }
  if (status === 401 && !path.startsWith("/auth/")) onSignedOut();
  return new ApiError(status, e.error || (status === 429 ? "Too many requests. Wait a moment and try again." : `The relay answered with HTTP ${status}.`), e.code);
}

export async function request(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
  let res: Response;
  try {
    res = await fetch(API + path, {
      method, signal, credentials: "same-origin",
      headers: { Accept: "application/json", "X-Requested-With": "beamhop", ...(body !== undefined && { "Content-Type": "application/json" }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch (e) {
    if ((e as Error).name === "AbortError") throw e;
    throw new ApiError(0, "Can’t reach the relay. Check your connection.");
  }
  if (!res.ok) throw failure(res.status, await res.text(), path);
  return res;
}
async function json<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const text = await (await request(method, path, body, signal)).text();
  return (text ? JSON.parse(text) : undefined) as T;
}

export const get = <T>(path: string, q?: Query, signal?: AbortSignal) => json<T>("GET", path + qs(q), undefined, signal);
export const items = <T>(path: string, q?: Query, signal?: AbortSignal) => get<{ items: T[] }>(path, q, signal).then((r) => r.items ?? []);
export const post = <T = unknown>(path: string, body: unknown = {}) => json<T>("POST", path, body);
export const put = <T = unknown>(path: string, body: unknown = {}) => json<T>("PUT", path, body);
export const patch = <T = unknown>(path: string, body: unknown = {}) => json<T>("PATCH", path, body);
export const del = <T = unknown>(path: string, body?: unknown) => json<T>("DELETE", path, body);
/** Sends a file as it is. */
export async function upload<T = unknown>(path: string, file: Blob): Promise<T> {
  let res: Response;
  try {
    res = await fetch(API + path, { method: "PUT", credentials: "same-origin", headers: { Accept: "application/json", "X-Requested-With": "beamhop", "Content-Type": "application/octet-stream" }, body: file });
  } catch {
    throw new ApiError(0, "The upload broke off. Check your connection.");
  }
  const text = await res.text();
  if (!res.ok) throw failure(res.status, text, path);
  return JSON.parse(text) as T;
}
export const enc = encodeURIComponent;

/** A blob whatever its moderation status, through the session (the public URL hides pending and blocked ones). */
export const mediaUrl = (sha256: string, thumb = false) => `${API}/media/${sha256}/raw${thumb ? "?thumb=1" : ""}`;
