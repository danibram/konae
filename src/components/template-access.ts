import { plainListProject, plainListPurpose, starterProject } from "../lib/starter";
import { applyTemplate, templateSource } from "../lib/templates";
import { templateCatalog } from "../lib/templates/catalog";
import type { MiniAppProject } from "../lib/types";

const shared = plainListProject(starterProject);
const notes = applyTemplate(starterProject, "notes");

function sameRules(files: MiniAppProject["files"], source: MiniAppProject["files"]) {
  return files["actions.json"] === source["actions.json"] && files["schema.sql"] === source["schema.sql"];
}

export function formRules(files: MiniAppProject["files"]) {
  const form = templateSource("form");
  return !!form && sameRules(files, form.files);
}

export function templateAccess(files: MiniAppProject["files"], visibility: "public" | "private") {
  if (visibility === "private" && sameRules(files, shared.files)) return plainListPurpose;
  if (sameRules(files, notes.files)) return templateCatalog.notes.sentence;
  if (visibility === "public" && sameRules(files, starterProject.files)) return templateCatalog.tasks.sentence;
  if (visibility === "public" && formRules(files)) return templateCatalog.form.sentence;
  return undefined;
}
