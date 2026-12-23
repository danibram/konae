export const settingsSectionIds = ["general", "rules", "sign-in", "users", "addresses", "features", "connections", "move"] as const;

export type SettingsSection = (typeof settingsSectionIds)[number];

type Section = { label: string; group?: "Access"; about: string; applies?: "now" | "on save" | "on deploy" };

export const settingsSections: Record<SettingsSection, Section> = {
  general: { label: "General", about: "The app's name and the address that receives its notices. Delete the app here too, or pause it once it is published." },
  rules: { label: "Rules", group: "Access", about: "Who can open the app and who can run each action.", applies: "on deploy" },
  "sign-in": { label: "Sign-in", group: "Access", about: "Whether people have accounts, who can create one and how they sign in.", applies: "on save" },
  users: { label: "Users", group: "Access", about: "Invite people and manage their accounts." },
  addresses: { label: "Addresses", about: "Where people open the app.", applies: "on save" },
  features: { label: "Features", about: "What the app can do. Turn on only what it uses.", applies: "now" },
  connections: { label: "Connections", about: "The secrets, keys and devices that other services use with the app.", applies: "on save" },
  move: { label: "Move the app", about: "Take the app to another installation, or replace it with an exported folder." },
};

export function settingsPath(section: SettingsSection): string {
  const { label, group } = settingsSections[section];
  return ["Settings", ...(group ? [group] : []), label].join(" > ");
}
