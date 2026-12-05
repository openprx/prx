import { createSignal } from "solid-js";
export const pinned = ["/chat", "/overview"];
export const [openTabs, setOpenTabs] = createSignal([...pinned]);
export function openTab(path: string) {
  setOpenTabs((current) => (current.includes(path) ? current : [...current, path]));
}
export function closeTab(path: string) {
  const tabs = openTabs();
  const i = tabs.indexOf(path);
  if (pinned.includes(path) || i < 0) return null;
  setOpenTabs(tabs.filter((x) => x !== path));
  return tabs[i + 1] ?? tabs[i - 1] ?? "/overview";
}
