import type { IconName } from "../components/Icon.svelte";
import type { Route } from "./router.svelte";

export interface NavItem { to: string; label: string; icon: IconName; perm?: string; words: string }
export const NAV: NavItem[][] = [
  [
    { to: "/", label: "Dashboard", icon: "dashboard", perm: "dashboard.view", words: "home stats metrics map charts" },
    { to: "/live", label: "Live", icon: "live", perm: "dashboard.view", words: "stream connections now" },
  ],
  [
    { to: "/reports", label: "Reports", icon: "reports", perm: "reports.view", words: "moderation queue flags" },
    { to: "/content", label: "Events", icon: "content", perm: "content.view", words: "notes content search import export bans" },
    { to: "/media", label: "Media", icon: "media", perm: "media.view", words: "blossom files images uploads" },
    { to: "/groups", label: "Groups", icon: "groups", perm: "groups.view", words: "chats nip-29" },
  ],
  [
    { to: "/users", label: "Users", icon: "users", perm: "users.view", words: "people pubkeys members ban allow" },
    { to: "/invites", label: "Invites", icon: "invites", perm: "invites.manage", words: "links codes qr" },
    { to: "/ip-rules", label: "IP rules", icon: "ip", perm: "ip.manage", words: "block address range firewall" },
    { to: "/admins", label: "Admins", icon: "admins", perm: "admins.manage", words: "roles staff moderators" },
  ],
  [
    { to: "/settings", label: "Settings", icon: "settings", perm: "settings.view", words: "access limits moderation retention word filters" },
    { to: "/storage", label: "Storage", icon: "storage", perm: "admins.manage", words: "blossom files s3 bucket r2 minio folder disk move database postgres postgresql lmdb migrate events" },
    { to: "/server", label: "Server", icon: "system", perm: "admins.manage", words: "address url proxy metrics token log backup daily scheduled restore import move migrate maintenance geoip location database" },
    { to: "/agents", label: "Agents", icon: "agents", words: "mcp ai claude assistant api key token oauth connect" },
    { to: "/plugins", label: "Plugins", icon: "plugins", perm: "plugins.view", words: "extensions wasm" },
    { to: "/audit", label: "Audit log", icon: "audit", perm: "audit.view", words: "history changes who" },
    { to: "/system", label: "System", icon: "info", perm: "dashboard.view", words: "version database memory nips" },
  ],
];
export const ACCOUNT: NavItem = { to: "/account", label: "Account", icon: "account", words: "password passkey two-factor sessions notifications theme privacy" };
export const TABS = ["/", "/reports", "/content", "/users"];

export const ROUTES: Route[] = [
  { path: "/", title: "Dashboard", perm: "dashboard.view", load: () => import("../pages/Dashboard.svelte") },
  { path: "/live", title: "Live", perm: "dashboard.view", load: () => import("../pages/Live.svelte") },
  { path: "/users", title: "Users", perm: "users.view", load: () => import("../pages/Users.svelte") },
  { path: "/users/:pubkey", title: "User", perm: "users.view", load: () => import("../pages/User.svelte") },
  { path: "/content", title: "Events", perm: "content.view", load: () => import("../pages/Content.svelte") },
  { path: "/reports", title: "Reports", perm: "reports.view", load: () => import("../pages/Reports.svelte") },
  { path: "/media", title: "Media", perm: "media.view", load: () => import("../pages/Media.svelte") },
  { path: "/groups", title: "Groups", perm: "groups.view", load: () => import("../pages/Groups.svelte") },
  { path: "/groups/:id", title: "Group", perm: "groups.view", load: () => import("../pages/Group.svelte") },
  { path: "/invites", title: "Invites", perm: "invites.manage", load: () => import("../pages/Invites.svelte") },
  { path: "/ip-rules", title: "IP rules", perm: "ip.manage", load: () => import("../pages/IpRules.svelte") },
  { path: "/admins", title: "Admins", perm: "users.view", load: () => import("../pages/Admins.svelte") },
  { path: "/plugins", title: "Plugins", perm: "plugins.view", load: () => import("../pages/Plugins.svelte") },
  { path: "/plugins/:name", title: "Plugin", perm: "plugins.view", load: () => import("../pages/Plugin.svelte") },
  { path: "/settings", title: "Settings", perm: "settings.view", load: () => import("../pages/Settings.svelte") },
  { path: "/settings/:section", title: "Settings", perm: "settings.view", load: () => import("../pages/Settings.svelte") },
  { path: "/storage", title: "Storage", perm: "admins.manage", load: () => import("../pages/Storage.svelte") },
  { path: "/server", title: "Server", perm: "admins.manage", load: () => import("../pages/Server.svelte") },
  { path: "/agents", title: "Agents", load: () => import("../pages/Agents.svelte") },
  { path: "/connect", title: "Connect an agent", load: () => import("../pages/Connect.svelte") },
  { path: "/audit", title: "Audit log", perm: "audit.view", load: () => import("../pages/Audit.svelte") },
  { path: "/account", title: "Account", load: () => import("../pages/Account.svelte") },
  { path: "/system", title: "System", perm: "dashboard.view", load: () => import("../pages/System.svelte") },
];
