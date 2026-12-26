type N = number | null | undefined;
const none = "–";
const ok = (n: N): n is number => n != null && Number.isFinite(n);
const full = new Intl.NumberFormat("en");
const compact = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const rel = new Intl.RelativeTimeFormat("en", { numeric: "always", style: "short" });

export const num = (n: N) => (ok(n) ? full.format(n) : none);
/** In full under 10,000, then 12.9K, 4.2M */
export const short = (n: N) => (ok(n) ? (Math.abs(n) < 10_000 ? full.format(Math.abs(n) < 100 ? Math.round(n * 10) / 10 : Math.round(n)) : compact.format(n)) : none);
export const rate = (n: N) => (ok(n) ? (n >= 100 ? short(Math.round(n)) : String(Math.round(n * 10) / 10)) : none);
export const percent = (n: N) => (ok(n) ? `${n < 10 ? Math.round(n * 10) / 10 : Math.round(n)}%` : none);
export const ms = (n: N) => (ok(n) ? (n >= 1000 ? `${(n / 1000).toFixed(1)} s` : `${n < 10 ? Math.round(n * 100) / 100 : Math.round(n)} ms`) : none);
export function bytes(n: N): string {
  if (!ok(n)) return none;
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${i && n < 100 ? Math.round(n * 10) / 10 : Math.round(n)} ${units[i]}`;
}
export const plural = (n: number, one: string, many = `${one}s`) => `${num(n)} ${n === 1 ? one : many}`;

export const now = () => Math.floor(Date.now() / 1000);
/** unix seconds → "3 min. ago" */
export function ago(t: N): string {
  if (!t) return "never";
  const s = t - Date.now() / 1000;
  const a = Math.abs(s);
  if (a < 5) return "just now";
  for (const [unit, len] of [["year", 31_536_000], ["month", 2_592_000], ["day", 86_400], ["hour", 3600], ["minute", 60], ["second", 1]] as const)
    if (a >= len) return rel.format(Math.trunc(s / len), unit);
  return "just now";
}
export const date = (t: N) => (t ? new Date(t * 1000).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" }) : none);
export const dateTime = (t: N) => (t ? new Date(t * 1000).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }) : none);
export function duration(s: N): string {
  if (!ok(s)) return none;
  const [d, h, m] = [Math.floor(s / 86400), Math.floor((s % 86400) / 3600), Math.floor((s % 3600) / 60)];
  return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : m ? `${m} min` : `${Math.floor(s)} s`;
}

const regions = new Intl.DisplayNames("en", { type: "region", fallback: "code" });
export function country(code: string): string {
  try {
    return regions.of(code) ?? code;
  } catch {
    return code;
  }
}
/** "Chrome on macOS" */
export function device(ua: string | null | undefined): string {
  if (!ua) return "Unknown device";
  const pick = (l: [RegExp, string][]) => l.find(([re]) => re.test(ua))?.[1];
  const app = pick([[/Edg\//, "Edge"], [/Firefox\//, "Firefox"], [/Chrome\//, "Chrome"], [/Safari\//, "Safari"]]);
  const os = pick([[/iPhone/, "iPhone"], [/iPad/, "iPad"], [/Android/, "Android"], [/Mac OS X/, "macOS"], [/Windows/, "Windows"], [/Linux/, "Linux"]]);
  return app && os ? `${app} on ${os}` : (app ?? os ?? ua.slice(0, 40));
}
