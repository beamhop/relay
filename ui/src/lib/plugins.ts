import { enc, post } from "./api";
import type { Action } from "./ui.svelte";

export const PLUGIN_STATE = { running: ["ok", "Running"], disabled: ["", "Off"], error: ["bad", "Failed"] } as const;
export async function togglePlugin(act: Action, name: string, el: HTMLInputElement) {
  const on = el.checked;
  if (!(await act.run(() => post(`/plugins/${enc(name)}/${on ? "enable" : "disable"}`), { done: `${name} turned ${on ? "on" : "off"}`, keys: ["plugins"] }))) el.checked = !on;
}
