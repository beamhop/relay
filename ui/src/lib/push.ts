import { get, post } from "./api";
import { BASE } from "./router.svelte";
import { b64 } from "./webauthn";

export type Topic = "reports" | "alerts";
export const pushSupported = () => "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
const registration = () => navigator.serviceWorker.getRegistration(`${BASE}/`);

export async function subscription(): Promise<PushSubscription | null> {
  return pushSupported() ? ((await (await registration())?.pushManager.getSubscription()) ?? null) : null;
}
export async function subscribe(topics: Topic[]): Promise<PushSubscription> {
  if ((await Notification.requestPermission()) !== "granted") throw new Error("Notifications are blocked for this site in the browser’s settings.");
  const { publicKey } = await get<{ publicKey: string | null }>("/push/vapid");
  if (!publicKey) throw new Error("This relay has push notifications turned off.");
  const reg = await registration();
  if (!reg) throw new Error("The panel’s service worker isn’t running. Reload the page and try again.");
  const sub = (await reg.pushManager.getSubscription()) ?? (await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: b64.decode(publicKey) }));
  await post("/push/subscribe", { subscription: sub.toJSON(), topics });
  localStorage.setItem("beamhop:push-topics", JSON.stringify(topics));
  return sub;
}
export async function unsubscribe() {
  const sub = await subscription();
  if (!sub) return;
  await post("/push/unsubscribe", { endpoint: sub.endpoint }).catch(() => {});
  await sub.unsubscribe();
}
export function savedTopics(): Topic[] {
  try {
    const v = JSON.parse(localStorage.getItem("beamhop:push-topics") ?? "") as Topic[];
    return v.filter((t) => t === "reports" || t === "alerts");
  } catch {
    return ["reports", "alerts"];
  }
}
