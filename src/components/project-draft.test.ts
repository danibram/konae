import { expect, test } from "bun:test";
import { createSavedProject, readDescribeDraft } from "./project-draft";

test("a new Project becomes available only after the source save confirms", async () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); }, removeItem: (key: string) => { values.delete(key); } };
  const save = Promise.withResolvers<number>();
  let complete = false;
  const creating = createSavedProject(storage, { save: () => save.promise }, [], "First app", "scratch", "Keep a list")
    .then((result) => { complete = true; return result; });

  await Promise.resolve();
  expect(complete).toBe(false);
  save.resolve(1);
  const result = await creating;
  expect(result.entry).toBe("agent");
  expect(result.project.name).toBe("First app");
  expect(readDescribeDraft(storage, result.project.id)).toBe("Keep a list");
});

test("the editor saves the chosen app design with both a description and a template", async () => {
  const storage = { getItem: () => null, setItem() {}, removeItem() {} };
  for (const template of ["scratch", "notes", "form"] as const) {
    let saved = "";
    const { project } = await createSavedProject(storage, {
      save: async (project) => { saved = project.files["styles.css"]!; return 1; },
    }, [], "Bookings", template, "Reserve a room", { designSystem: "linear", accent: "#146c60" });
    expect(saved).toBe(project.files["styles.css"]!);
    expect(saved.startsWith("/* Konae design: linear #146c60 */")).toBe(true);
    expect(saved).toContain("--ds-accent: #146c60;");
    if (template === "notes") expect(saved).toContain(".landing {");
  }
});
