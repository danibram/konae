import { settingsSectionIds, type SettingsSection } from "../components/settings-sections";
import type { PanelId } from "../ui/layout";

export type EditorDoor = "preview" | "agent" | "code" | "settings";

const linkedPanels = ["code", "data", "files", "activity", "settings"] as const satisfies readonly PanelId[];

export function placeFromHash(hash: string): { panel: PanelId; section?: SettingsSection } | null {
  const [name, sub] = hash.replace(/^#/, "").split("/");
  const panel = linkedPanels.find((item) => item === name);
  if (!panel) return null;
  const section = panel === "settings" ? settingsSectionIds.find((item) => item === (sub === "sign-in" ? "users" : sub)) : undefined;
  return section ? { panel, section } : { panel };
}

export function hashForPlace(panel: PanelId, section: SettingsSection): string {
  if (!linkedPanels.some((item) => item === panel)) return "";
  return panel === "settings" ? `#settings/${section}` : `#${panel}`;
}
