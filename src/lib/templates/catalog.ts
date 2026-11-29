export type TemplateId = "tasks" | "notes" | "members" | "form" | "webhook" | "digest" | "gallery";

export type TemplateChoice = { id: TemplateId; name: string; sentence: string; visibility: "public" | "private" };

export const defaultTemplate: TemplateId = "notes";

export const templateChoices: readonly TemplateChoice[] = [
  { id: "tasks", name: "Shared list", sentence: "Anyone with the link adds and ticks off rows.", visibility: "public" },
  { id: "notes", name: "Private notes", sentence: "Each person signs in and sees only their own.", visibility: "private" },
  { id: "members", name: "Members with roles", sentence: "People sign in and post; the owner makes some of them admins who can moderate.", visibility: "private" },
  { id: "form", name: "Public form", sentence: "Anyone can send a message; the owner gets an email and reads them all here.", visibility: "public" },
  { id: "webhook", name: "Webhook receiver", sentence: "Another service sends signed events to the app; the owner reads them here.", visibility: "private" },
  { id: "digest", name: "Nightly digest", sentence: "Members write entries; each morning every member gets an email listing what they wrote the day before.", visibility: "private" },
  { id: "gallery", name: "File gallery", sentence: "Signed-in people add images and every visitor sees them.", visibility: "public" },
];
