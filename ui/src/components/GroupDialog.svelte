<script lang="ts">
  import { enc, patch, post } from "../lib/api";
  import type { Field, Values } from "../lib/fields";
  import { router } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import type { Group } from "../lib/types";
  import { Action } from "../lib/ui.svelte";
  import Dialog from "./Dialog.svelte";
  import Fields from "./Fields.svelte";

  /** Creates a group, or edits `g`. */
  let { g, onclose }: { g?: Group; onclose: () => void } = $props();
  const act = new Action();
  // svelte-ignore state_referenced_locally
  let values = $state.raw<Values>(g ? { name: g.name, about: g.about, picture: g.picture, private: g.private, closed: g.closed, restricted: !!g.restricted, hidden: !!g.hidden } : { admin: session.me?.pubkey });
  const FIELDS: Field[] = $derived([
    { key: "name", type: "text", label: "Name" },
    { key: "picture", type: "url", label: "Picture address" },
    { key: "about", type: "long", label: "Description" },
    ...(g ? [] : [
      { key: "admin", type: "pubkey", label: "Group admin", hint: "Can manage it from their Nostr client." },
      { key: "id", type: "text", label: "Id", placeholder: "Chosen for you", hint: "Part of the group’s address; can’t be changed later." },
    ] as Field[]),
    { key: "private", type: "switch", label: "Private", hint: "Only members can read." },
    { key: "closed", type: "switch", label: "Closed", hint: "Requests to join aren’t accepted automatically." },
    { key: "restricted", type: "switch", label: "Only members can write" },
    { key: "hidden", type: "switch", label: "Hidden", hint: "Not shown to people outside the group." },
  ]);
  async function save() {
    const r = await act.run(() => (g ? patch<Group>(`/groups/${enc(g.id)}`, values) : post<Group>("/groups", values)), { done: g ? "Group saved" : "Group created", keys: ["groups"] });
    if (!r) return;
    onclose();
    if (!g) void router.go(`/groups/${enc(r.value.id)}`);
  }
</script>

<Dialog title={g ? "Edit group" : "New group"} wide {onclose} onsubmit={save}>
  <Fields fields={FIELDS} bind:values />
  {#snippet actions()}<button type="button" class="btn" onclick={onclose}>Cancel</button><button class="btn main" disabled={act.busy}>{g ? "Save" : "Create group"}</button>{/snippet}
</Dialog>
