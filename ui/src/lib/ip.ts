const OCTET = "(?:25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)";
const V4 = new RegExp(`^(?:${OCTET}\\.){3}${OCTET}(?:/(?:3[0-2]|[12]?\\d))?$`);

/** The address part of an IPv6 rule in its shortest form, or undefined. */
function v6(addr: string): string | undefined {
  try {
    return addr.includes(":") ? new URL(`http://[${addr}]/`).hostname.slice(1, -1) : undefined;
  } catch {
    return undefined;
  }
}
export function validCidr(s: string): boolean {
  if (V4.test(s)) return true;
  const [addr, bits, ...rest] = s.split("/");
  return !rest.length && !!v6(addr) && (bits === undefined || (/^\d{1,3}$/.test(bits) && Number(bits) <= 128));
}
/** Two spellings of the same rule have the same key. */
export function cidrKey(s: string): string {
  const [addr, bits] = s.trim().toLowerCase().split("/");
  const long = addr.includes(":") ? 128 : 32;
  return `${v6(addr) ?? addr}/${bits ?? long}`;
}
/** How many addresses a rule covers, in words. */
export function coverage(s: string): string {
  const [addr, b] = s.split("/");
  const six = addr.includes(":");
  const bits = b === undefined ? (six ? 128 : 32) : Number(b);
  const about = (n: number) => {
    for (const [v, w] of [[1e18, "quintillion"], [1e15, "quadrillion"], [1e12, "trillion"], [1e9, "billion"], [1e6, "million"]] as const) if (n >= v) return `about ${Math.round((n / v) * 10) / 10} ${w}`;
    return n.toLocaleString("en");
  };
  if (!bits) return `every IPv${six ? 6 : 4} address`;
  if (!six) return bits === 32 ? "one address" : `${about(2 ** (32 - bits))} addresses`;
  return bits === 128 ? "one address" : bits > 64 ? `${about(2 ** (128 - bits))} addresses` : bits === 64 ? "one network (a /64, usually one home or server)" : `${about(2 ** (64 - bits))} networks, each usually one home or server`;
}
