import { del, enc, post } from "./api";
import { plural } from "./format";
import type { Filter } from "./types";
import { ask, toast, type Action } from "./ui.svelte";

type Result = { deleted?: number; truncated?: boolean };
const KEYS = ["events", "user", "reports"];

/** Asks, then deletes events by id or by filter. `what` names the matches of a filter. */
export async function deleteEvents(act: Action, target: { ids: string[] } | { filters: Filter[] }, what = "") {
  const byIds = "ids" in target;
  const a = await ask(
    byIds
      ? { title: target.ids.length === 1 ? "Delete this event?" : `Delete ${target.ids.length} events?`, text: "This can’t be undone.", confirm: "Delete", danger: true, input: { label: "Reason (optional)" } }
      : {
          title: `Delete ${what || "every event that matches"}?`, text: "This can’t be undone. It also deletes matches that aren’t loaded on this page.", code: what ? undefined : JSON.stringify(target.filters, null, 2),
          confirm: "Delete all", danger: true, input: { label: "Type DELETE to confirm", mustBe: "DELETE" },
        },
  );
  if (!a) return;
  return go(act, target, byIds ? a.input || undefined : undefined);
}
async function go(act: Action, target: { ids: string[] } | { filters: Filter[] }, reason?: string) {
  const single = "ids" in target && target.ids.length === 1;
  const r = await act.run(() => (single ? del<Result>(`/events/${enc(target.ids[0])}`, reason ? { reason } : undefined) : post<Result>("/events/delete", { ...target, reason })), { keys: KEYS });
  if (!r) return;
  const n = r.value?.deleted ?? ("ids" in target ? target.ids.length : 0);
  if (r.value?.truncated) toast("warn", `${plural(n, "event")} deleted, more still match`, { sticky: true, action: { label: "Delete more", run: () => void go(act, target, reason) } });
  else toast("ok", `${plural(n, "event")} deleted`);
  return r;
}
