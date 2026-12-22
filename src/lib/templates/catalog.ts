export type TemplateId = "tasks" | "notes" | "members" | "form" | "webhook" | "digest" | "gallery";

export type TemplateChoice = { id: TemplateId; name: string; sentence: string; visibility: "public" | "private" };

export const defaultTemplate: TemplateId = "notes";

export const templateCatalog = {
  tasks: { id: "tasks", name: "Shared list", sentence: "Anyone with the link adds and ticks off rows.", visibility: "public" },
  notes: { id: "notes", name: "Private notes", sentence: "Each person signs in and sees only their own.", visibility: "private" },
  members: { id: "members", name: "Members with roles", sentence: "Members post and app administrators moderate.", visibility: "private" },
  form: { id: "form", name: "Public form", sentence: "Anyone can send a message and you choose who can read the inbox.", visibility: "public" },
  webhook: { id: "webhook", name: "Webhook receiver", sentence: "App administrators read signed events sent by another service.", visibility: "private" },
  digest: { id: "digest", name: "Nightly digest", sentence: "Each morning the app emails writers their own entries from yesterday.", visibility: "private" },
  gallery: { id: "gallery", name: "File gallery", sentence: "Signed-in people add images and every visitor sees them.", visibility: "public" },
} satisfies { [Id in TemplateId]: TemplateChoice & { id: Id } };

export const templateChoices: readonly TemplateChoice[] = Object.values(templateCatalog);
