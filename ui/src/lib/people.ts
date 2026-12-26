/** What staff can do to a user, with the questions asked first; shared by the list and the user page. */
import { del, enc, patch, post, put } from "./api";
import { nameOf } from "./nostr";
import type { Role, User } from "./types";
import { ask, type Action } from "./ui.svelte";

export const ROLES: { value: Role; label: string; text: string }[] = [
  { value: "owner", label: "Owner", text: "Can do everything, including choosing who else has a role." },
  { value: "admin", label: "Admin", text: "Can do everything except choosing who has a role." },
  { value: "moderator", label: "Moderator", text: "Handles users, content, reports, media and invites." },
  { value: "viewer", label: "Viewer", text: "Can look at everything a moderator sees, but change nothing." },
];
export const roleName = (r: Role) => ROLES.find((x) => x.value === r)?.label ?? r;
const KEYS = ["users", "user", "events", "media", "reports"];
type Who = Pick<User, "pubkey" | "profile">;

export async function ban(act: Action, u: Who) {
  const a = await ask({
    title: `Ban ${nameOf(u.pubkey, u.profile)}?`, text: "They can’t publish or upload any more.", confirm: "Ban", danger: true,
    input: { label: "Reason (optional)", placeholder: "Spam" },
    options: [{ key: "disconnect", label: "Disconnect them now", on: true }, { key: "deleteEvents", label: "Delete their events" }, { key: "deleteMedia", label: "Delete their media" }],
  });
  return a && act.run(() => post(`/users/${enc(u.pubkey)}/ban`, { reason: a.input || undefined, ...a.options }), { done: "User banned", keys: KEYS });
}
export const simple = (act: Action, u: Who, what: "unban" | "mute" | "unmute") =>
  act.run(() => post(`/users/${enc(u.pubkey)}/${what}`), { done: { unban: "Ban lifted", mute: "User muted", unmute: "User unmuted" }[what], keys: ["users", "user"] });
export const allow = (act: Action, u: Who, allowed: boolean) =>
  act.run(() => patch(`/users/${enc(u.pubkey)}`, { allowed }), { done: allowed ? "Added to the allow-list" : "Removed from the allow-list", keys: ["users", "user"] });
export const deny = (act: Action, u: Who, denied: boolean) =>
  act.run(() => patch(`/users/${enc(u.pubkey)}`, { denied }), { done: denied ? "Added to the deny-list" : "Removed from the deny-list", keys: ["users", "user"] });

export async function remove(act: Action, u: Who) {
  const a = await ask({
    title: `Delete ${nameOf(u.pubkey, u.profile)}?`, confirm: "Delete user", danger: true,
    text: "Removes this person with all their events and media. This can’t be undone. They aren’t banned, so they can come back.",
  });
  return a && act.run(() => del(`/users/${enc(u.pubkey)}`), { done: "User deleted", keys: KEYS });
}
export async function setRole(act: Action, u: Who & { role?: Role | null }, role: Role | null) {
  if (role === "owner" || !role) {
    const a = await ask({
      title: role ? `Make ${nameOf(u.pubkey, u.profile)} an owner?` : `Remove ${nameOf(u.pubkey, u.profile)}’s role?`, danger: true, confirm: role ? "Make owner" : "Remove role",
      text: role ? "Owners can do everything, including removing you." : "They are signed out of this panel and their password and passkeys are deleted.",
    });
    if (!a) return;
  }
  return act.run(() => put(`/users/${enc(u.pubkey)}/role`, { role }), { done: role ? `Role set to ${roleName(role).toLowerCase()}` : "Role removed", keys: ["users", "user"] });
}
