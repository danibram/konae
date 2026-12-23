import { describe, expect, test } from "bun:test";
import { createDirectory, createFile, normalizeProjectPath, protectedProjectPaths, removePath } from "./project-files";

describe("project file tree", () => {
  test("an owner creates nested files and empty directories through project paths", () => {
    expect(normalizeProjectPath(" /src/features/tasks.ts ")).toBe("src/features/tasks.ts");
    expect(normalizeProjectPath("../../secret")).toBeNull();

    const withDirectory = createDirectory({ files: {}, directories: [] }, "src/features");
    const withFile = createFile(withDirectory, "src/features/tasks.ts", "export const tasks = [];");

    expect(withFile.directories).toEqual(["src", "src/features"]);
    expect(withFile.files).toEqual({ "src/features/tasks.ts": "export const tasks = [];" });
  });

  test("removing a directory removes its descendants without touching sibling paths", () => {
    const tree = {
      directories: ["src", "src/features", "src/shared"],
      files: { "src/features/tasks.ts": "tasks", "src/shared/dom.ts": "dom", "index.html": "home" },
    };

    expect(removePath(tree, "src/features")).toEqual({
      directories: ["src", "src/shared"], files: { "src/shared/dom.ts": "dom", "index.html": "home" } });
  });

  test("a delete takes the encoding of a file that is not text with it", () => {
    const tree = { files: { "index.html": "home", "public/logo.png": "iVBORw0KGgo=" }, directories: ["public"], encodings: { "public/logo.png": "base64" as const } };
    expect(removePath(tree, "public").encodings).toBeUndefined();
    expect(removePath(tree, "index.html").encodings).toEqual({ "public/logo.png": "base64" });
    expect(createFile(tree, "src/a.ts").encodings).toEqual({ "public/logo.png": "base64" });
  });

  test("refuses to create a reserved project file or anything inside one", () => {
    const tree = { files: { "app.js": "app", "schema.sql": "" }, directories: [] };
    expect(() => createFile(tree, "schema.sql")).toThrow("schema.sql is a reserved project file. Choose another name.");
    expect(() => createFile(tree, "/schema.sql/")).toThrow("schema.sql is a reserved project file");
    expect(() => createDirectory(tree, "schema.sql")).toThrow("schema.sql is a reserved project file");
    expect(() => createFile(tree, "actions.json/x.json")).toThrow("actions.json is a reserved project file");
    expect(createFile(tree, "src/schema.ts").files["src/schema.ts"]).toBe("");
  });

  test("a deleted schema.sql or actions.json can be created again under its exact name", () => {
    const tree = { files: { "app.js": "app", "schema.sql": "", "actions.json": "" }, directories: [] };
    expect(createFile(removePath(tree, "schema.sql"), "schema.sql").files["schema.sql"]).toBe("");
    expect(createFile(removePath(tree, "actions.json"), "/actions.json").files["actions.json"]).toBe("");
    expect(() => createFile(removePath(tree, "actions.json"), "Actions.json")).toThrow("actions.json is a reserved project file");
  });

  test("schema-transforms.json is a reserved source file owners may create", () => {
    expect(protectedProjectPaths.has("schema-transforms.json")).toBe(false);
    const created = createFile({ files: {}, directories: [] }, "schema-transforms.json", "{\"version\":1,\"transitions\":[]}");
    expect(created.files["schema-transforms.json"]).toContain("transitions");
    expect(() => createFile({ files: {}, directories: [] }, "Schema-Transforms.json")).toThrow("schema-transforms.json is a reserved project file");
  });

  test("actions.json and schema.sql may be removed, while the page entry files stay", () => {
    expect(protectedProjectPaths.has("actions.json")).toBe(false);
    expect(protectedProjectPaths.has("schema.sql")).toBe(false);
    expect(protectedProjectPaths.has("index.html")).toBe(true);
    expect(protectedProjectPaths.has("styles.css")).toBe(true);
    expect(protectedProjectPaths.has("app.js")).toBe(true);
  });

  test("compares reserved paths and collisions without case", () => {
    const tree = { files: { "app.js": "app", "src/Label.js": "l" }, directories: ["docs"] };
    expect(() => createFile(tree, "App.js")).toThrow("app.js is a reserved project file");
    expect(() => createFile(tree, "SCHEMA.SQL")).toThrow("schema.sql is a reserved project file");
    expect(() => createFile(tree, "Index.html")).toThrow("index.html is a reserved project file");
    expect(() => createDirectory(tree, "Actions.JSON/x")).toThrow("actions.json is a reserved project file");
    expect(() => createFile(tree, "src/label.js")).toThrow("A file already exists at src/Label.js.");
    expect(() => createFile(tree, "SRC/LABEL.JS")).toThrow("A file already exists at src/Label.js.");
    expect(() => createFile(tree, "Docs")).toThrow("A directory already exists at docs.");
    expect(() => createFile(tree, "Src")).toThrow("A directory already exists at src.");
    expect(() => createFile(tree, "src/Label.JS/x.js")).toThrow("src/Label.js is a file");
    expect(() => createDirectory(tree, "SRC/label.js")).toThrow("A file already exists at src/Label.js.");
    expect(createFile(tree, "src/label2.js").files["src/label2.js"]).toBe("");
  });

  test("path errors read as one sentence", () => {
    expect(() => createFile({ files: {}, directories: [] }, "../x.js")).toThrow('Use a relative project path, without "." or ".." segments.');
  });

  test("refuses a file or directory under an existing file", () => {
    const tree = { files: { "lib.js": "lib" }, directories: [] };
    expect(() => createFile(tree, "lib.js/x.js")).toThrow("lib.js is a file");
    expect(() => createDirectory(tree, "lib.js/sub")).toThrow("lib.js is a file");
  });
  test("a new file, folder or name the sources cannot hold is refused with the save's sentence", () => {
    const rule = "A path inside app/ is at most 240 bytes, with no control character, no space at either end, no backslash, no empty part, and no part that starts with a dot or is node_modules.";
    expect(() => createFile({ files: {}, directories: [] }, ".env")).toThrow(`The sources cannot hold the path ".env". ${rule}`);
    expect(() => createFile({ files: {}, directories: [] }, "node_modules/x.js")).toThrow(`The sources cannot hold the path "node_modules/x.js". ${rule}`);
    expect(() => createDirectory({ files: {}, directories: [] }, "public/.well-known")).toThrow(`The sources cannot hold the path "public/.well-known". ${rule}`);
  });
});
