export type TemplateId = "tasks" | "notes" | "members" | "form" | "webhook" | "digest" | "gallery";

export type TemplateChoice = { id: TemplateId; name: string; sentence: string; visibility: "public" | "private" };

export const defaultTemplate: TemplateId = "notes";

export const templateCatalog = {
  tasks: { id: "tasks", name: "Shared list", sentence: "Anyone with the link adds and ticks off rows.", visibility: "public" },
  notes: { id: "notes", name: "Private notes", sentence: "Each person signs in and sees only their own.", visibility: "private" },
  members: { id: "members", name: "Members with roles", sentence: "People sign in and post; the owner makes some of them admins who can moderate.", visibility: "private" },
  form: { id: "form", name: "Public form", sentence: "Anyone can send a message; the owner gets an email and reads them all here.", visibility: "public" },
  webhook: { id: "webhook", name: "Webhook receiver", sentence: "Another service sends signed events to the app; the owner reads them here.", visibility: "private" },
  digest: { id: "digest", name: "Nightly digest", sentence: "Members write entries; each morning every member gets an email listing what they wrote the day before.", visibility: "private" },
  gallery: { id: "gallery", name: "File gallery", sentence: "Signed-in people add images and every visitor sees them.", visibility: "public" },
} satisfies { [Id in TemplateId]: TemplateChoice & { id: Id } };

export const templateChoices: readonly TemplateChoice[] = Object.values(templateCatalog);
