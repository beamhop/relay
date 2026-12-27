// Opens every page as an owner and fails on console errors, failed requests or an error on the page.
//   node test/smoke.mjs                                      against the mock, which it starts (build the panel first)
//   URL=https://relay.example.com NSEC=nsec1… node test/smoke.mjs   against a real relay, with an owner's key
// SHOTS=dir also saves screenshots of every page: desktop and phone, light and dark.
import { spawn } from "node:child_process";
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(import.meta.url)("playwright");
const mock = !process.env.URL;
const PORT = process.env.PORT ?? "4123";
const base = `${(process.env.URL ?? `http://localhost:${PORT}`).replace(/\/$/, "")}/admin`;
const nsec = process.env.NSEC ?? "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
const shots = process.env.SHOTS;
if (shots) mkdirSync(shots, { recursive: true });

let server;
if (mock) {
  server = spawn(process.execPath, [join(dirname(fileURLToPath(import.meta.url)), "../mock/server.mjs")], { env: { ...process.env, PORT, FILL: "1" }, stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((ok, no) => {
    server.stdout.once("data", ok);
    server.once("exit", () => no(new Error("the mock server stopped")));
  });
}
const problems = [];
const browser = await chromium.launch();
try {
  const views = shots ? ["desktop-light", "desktop-dark", "phone-light", "phone-dark"] : ["desktop-light", "phone-dark"];
  for (const view of views) {
    const phone = view.startsWith("phone");
    const context = await browser.newContext({
      viewport: phone ? { width: 390, height: 844 } : { width: 1360, height: 900 }, hasTouch: phone, isMobile: phone, colorScheme: view.endsWith("dark") ? "dark" : "light", reducedMotion: "reduce",
    });
    const page = await context.newPage();
    let at = "sign-in";
    const note = (what) => problems.push(`${view} ${at}: ${what}`);
    // the very first request asks who is signed in: 401 is the right answer
    page.on("console", (m) => ["error", "warning"].includes(m.type()) && !(at === "sign-in" && /401/.test(m.text())) && note(`${m.text()} ${m.location().url}`));
    page.on("pageerror", (e) => note(String(e)));
    page.on("request", (r) => !r.url().startsWith(new URL(base).origin) && !/^(data|blob):/.test(r.url()) && note(`outside request: ${r.url()}`));
    const visit = async (name, path) => {
      at = name;
      await page.goto(base + path);
      await page.locator("main h1").first().waitFor({ state: "attached" });
      await page.waitForFunction(() => !document.querySelector('[role="status"][aria-label="Loading"]'), undefined, { timeout: 15_000 }).catch(() => note("still loading after 15 s"));
      await page.waitForTimeout(shots ? 500 : 150);
      const alert = await page.locator('main [role="alert"]').allTextContents();
      if (alert.length) note(`shows an error: ${alert.join("; ")}`);
      const wide = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
      if (wide > 1) note(`is ${wide}px too wide`);
      const bare = await page.evaluate(() => [...document.querySelectorAll("button, a[href], input, select, textarea")].filter((e) => e.checkVisibility() && !(e.textContent.trim() || e.ariaLabel || e.title || e.labels?.length || e.placeholder)).map((e) => e.outerHTML.slice(0, 120)));
      if (bare.length) note(`controls without a name: ${bare.join(" ")}`);
      if (shots) await page.screenshot({ path: join(shots, `${name}-${view}.png`), fullPage: true });
    };

    await page.goto(`${base}/`);
    await page.getByRole("button", { name: "Private key" }).waitFor();
    if (shots) await page.screenshot({ path: join(shots, `login-${view}.png`) });
    await page.getByRole("button", { name: "Private key" }).click();
    await page.getByLabel("Private key").fill(nsec);
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.locator("#main h1").first().waitFor({ state: "attached" });

    for (const p of ["", "live", "live?tab=connections", "reports", "content", "content?tab=bans", "media", "groups", "users", "invites", "ip-rules", "admins", "storage", "server", "agents", "connect?client_id=x", "plugins", "audit", "system", "account"]) await visit(p.replace(/\W+/g, "-") || "dashboard", `/${p}`);
    for (const s of ["info", "access", "limits", "moderation", "retention", "nip05", "groups", "search", "blossom"]) await visit(`settings-${s}`, `/settings/${s}`);
    // one page of each kind that lists link to
    for (const [name, list, link] of [["user", "/users", '.item a[href*="/users/"]'], ["group", "/groups", 'a[href*="/groups/"]'], ["plugin", "/plugins", 'a[href*="/plugins/"]']]) {
      at = name;
      await page.goto(base + list);
      await page.locator("main h1").waitFor();
      const a = page.locator(`main ${link}`).first();
      if (await a.waitFor({ timeout: 4000 }).then(() => true, () => false)) await visit(name, (await a.getAttribute("href")).replace("/admin", ""));
    }
    at = "palette";
    await page.keyboard.press("Control+k");
    await page.getByRole("combobox", { name: "Find a page" }).fill("retention");
    await page.keyboard.press("Enter");
    await page.waitForURL("**/settings/retention", { timeout: 5000 }).catch(() => note("didn’t open the settings"));
    await context.close();
  }
} finally {
  await browser.close();
  server?.kill();
}
if (problems.length) {
  console.error([...new Set(problems)].join("\n"));
  process.exit(1);
}
console.log("Every page opened without errors.");
