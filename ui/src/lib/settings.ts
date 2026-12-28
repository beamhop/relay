import type { Field } from "./fields";

export interface Section { key: string; title: string; text: string; groups: { title?: string; hint?: string; fields: Field[] }[] }

const who = (verb: string): Field["options"] => [
  { value: "anyone", label: "Anyone", hint: `Every pubkey can ${verb}.` },
  { value: "members", label: "Members", hint: "People on the allow-list and staff. On a public relay everyone counts as a member." },
  { value: "admins", label: "Staff only", hint: "Owners, admins and moderators." },
];

export const SECTIONS: Section[] = [
  {
    key: "info", title: "Relay info", text: "What clients show about this relay before someone connects.",
    groups: [{
      fields: [
        { key: "name", label: "Name", type: "text" },
        { key: "contact", label: "Contact", type: "text", placeholder: "mailto:admin@example.com" },
        { key: "description", label: "Description", type: "long" },
        { key: "icon", label: "Icon URL", type: "url", placeholder: "https://" },
        { key: "banner", label: "Banner URL", type: "url", placeholder: "https://" },
        { key: "pubkey", label: "Operator’s pubkey", type: "pubkey", hint: "Shown as the person who runs this relay." },
        { key: "termsOfService", label: "Terms of service URL", type: "url", placeholder: "https://" },
        { key: "postingPolicy", label: "Posting policy URL", type: "url", placeholder: "https://" },
      ],
    }],
  },
  {
    key: "access", title: "Access", text: "Who can publish to and read from this relay.",
    groups: [{
      fields: [
        {
          key: "mode", label: "Who can publish", type: "radio",
          options: [
            { value: "public", label: "Public", hint: "Anyone can publish, except people you banned or put on the deny-list." },
            { value: "whitelist", label: "Allow-list", hint: "Only people on the allow-list and staff can publish. Add them under Users." },
            { value: "invite", label: "Invite only", hint: "Like the allow-list, but people add themselves with an invite link." },
            { value: "auth-required", label: "Signed in", hint: "Anyone can publish and read, but their client must first prove who they are (NIP-42)." },
          ],
        },
        { key: "authForWrite", label: "Sign in to publish", type: "switch", hint: "Clients must authenticate (NIP-42) before they send events." },
        { key: "authForRead", label: "Sign in to read", type: "switch", hint: "Clients must authenticate (NIP-42) before they request events." },
        { key: "allowInboundToMembers", label: "Accept replies and messages to members", type: "switch", hint: "On an allow-list or invite relay, others may still send notes, direct messages, reactions and zaps that tag a member." },
      ],
    }],
  },
  {
    key: "limits", title: "Limits", text: "How much a single client may send, ask for and keep open.",
    groups: [
      {
        title: "Rates", hint: "Counted per person and per address. You can give someone their own limits on their user page. 0 means no limit.",
        fields: [
          { key: "eventsPerMinute", label: "Events per minute", type: "number", min: 0 },
          { key: "reqPerMinute", label: "Requests per minute", type: "number", min: 0 },
          { key: "connectionsPerIp", label: "Connections per address", type: "number", min: 0 },
        ],
      },
      {
        title: "Events",
        fields: [
          { key: "maxMessageBytes", label: "Largest message", type: "bytes" },
          { key: "maxEventBytes", label: "Largest event", type: "bytes" },
          { key: "maxContentLength", label: "Longest content", type: "number", min: 0, unit: "characters" },
          { key: "maxEventTags", label: "Most tags per event", type: "number", min: 0 },
          { key: "minPowDifficulty", label: "Proof of work", type: "number", min: 0, max: 256, unit: "bits", hint: "Work each event must show (NIP-13). 0 means none." },
          { key: "createdAtUpperSec", label: "How far in the future", type: "number", min: 0, unit: "seconds", hint: "Events dated later than this are refused." },
          { key: "createdAtLowerSec", label: "How old", type: "number", min: 0, unit: "seconds", hint: "Older events are refused. 0 accepts any age." },
        ],
      },
      {
        title: "Requests",
        fields: [
          { key: "maxSubscriptions", label: "Open subscriptions per connection", type: "number", min: 1 },
          { key: "maxFilters", label: "Filters per request", type: "number", min: 1 },
          { key: "maxLimit", label: "Most events per filter", type: "number", min: 1 },
          { key: "defaultLimit", label: "Events when no limit is given", type: "number", min: 1 },
        ],
      },
      {
        title: "Whole relay", hint: "Shared by everyone. 0 means no limit.",
        fields: [
          { key: "maxConnections", label: "Connections", type: "number", min: 0 },
          { key: "maxTotalFilterWeight", label: "Values in open filters", type: "number", min: 0, hint: "Every id, author, kind and tag value in all open subscriptions counts as one." },
        ],
      },
    ],
  },
  {
    key: "moderation", title: "Moderation", text: "Which events the relay refuses or flags by itself.",
    groups: [{
      fields: [
        { key: "kindAllowlist", label: "Only accept these kinds", type: "kinds", placeholder: "All kinds" },
        { key: "kindBlocklist", label: "Refuse these kinds", type: "kinds", placeholder: "None" },
        { key: "autoBanReportThreshold", label: "Ban after this many reports", type: "number", min: 0, hint: "Counts different members who reported the same person. 0 turns it off." },
      ],
    }],
  },
  {
    key: "retention", title: "Retention", text: "Which events are deleted when they get old. Deleted events can’t be brought back.",
    groups: [{
      fields: [
        { key: "intervalMinutes", label: "Run the rules every", type: "number", min: 1, unit: "minutes" },
        { key: "auditLogDays", label: "Keep the audit log for", type: "number", min: 0, unit: "days", hint: "0 keeps it forever." },
      ],
    }],
  },
  {
    key: "nip05", title: "Names", text: "Readable name@domain addresses for your users (NIP-05). Set a person’s name on their user page.",
    groups: [{
      fields: [
        { key: "enabled", label: "Answer name lookups", type: "switch", hint: "Serves /.well-known/nostr.json." },
        { key: "domain", label: "Domain", type: "text", placeholder: "relay.example.com", hint: "When set, lookups for other hosts aren’t answered." },
        { key: "relays", label: "Relays to recommend", type: "list", placeholder: "wss://", pattern: /^wss?:\/\/\S+$/ },
      ],
    }],
  },
  {
    key: "groups", title: "Groups", text: "Group chats hosted by this relay (NIP-29).",
    groups: [{
      fields: [
        { key: "enabled", label: "Host groups", type: "switch" },
        { key: "creation", label: "Who can create a group", type: "radio", options: who("create one") },
      ],
    }],
  },
  { key: "search", title: "Search", text: "Full-text search over notes and profiles (NIP-50).", groups: [{ fields: [{ key: "enabled", label: "Answer searches", type: "switch", hint: "Also used by the search field on the Events page." }] }] },
  {
    key: "blossom", title: "Media", text: "Files uploaded to this relay’s media server (Blossom).",
    groups: [{
      fields: [
        { key: "maxUploadBytes", label: "Largest file", type: "bytes" },
        { key: "defaultQuotaBytes", label: "Storage per person", type: "bytes", hint: "0 means no limit. You can set someone’s own quota on their user page." },
        { key: "maxTotalBytes", label: "Storage for all uploads", type: "bytes", hint: "0 means no limit." },
        { key: "minFreeBytes", label: "Keep free on the disk", type: "bytes", hint: "Uploads are refused when less than this would be left." },
        { key: "allowedMimeTypes", label: "File types", type: "list", placeholder: "image/*", pattern: /^[\w.+-]+\/[\w.+*-]+$/, hint: "Use image/* for every kind of image." },
        { key: "uploadAccess", label: "Who can upload", type: "radio", options: who("upload"), hint: "Keys are free to make, so opening this to everyone means strangers can use all of the storage above." },
        { key: "requireApproval", label: "Review uploads first", type: "switch", hint: "New files stay hidden until a moderator approves them." },
        { key: "stripExif", label: "Remove photo metadata", type: "switch", hint: "Deletes location and camera details from images." },
        { key: "thumbnails", label: "Make thumbnails", type: "switch" },
      ],
    }],
  },
];
