import { Database } from "bun:sqlite";
import { expect, test } from "bun:test";
import { parseServerActionSource, resolveServerAction } from "../../kernel/actions";
import { cloneStarter, plainListProject } from "../starter";
import { applyTemplate, type TemplateId } from "./index";

function run(id: TemplateId | "plain", testAccess: (call: (name: string, actor: string | null, input?: Record<string, unknown>) => unknown, db: Database) => void) {
  const project = id === "plain" ? plainListProject(cloneStarter()) : applyTemplate(cloneStarter(), id);
  const db = new Database(":memory:");
  try {
    db.exec(project.files["schema.sql"]);
    const actions = parseServerActionSource(project.files["actions.json"]);
    testAccess((name, actorId, input = {}) => {
      const { action, params } = resolveServerAction(actions, name, input, { actorId, now: 10 });
      const query = db.query(action.statement);
      return action.kind === "query" ? query.all(...params) : query.run(...params).changes;
    }, db);
  } finally { db.close(); }
}

test("plain list members share tasks and the public list accepts visitors", () => {
  run("plain", (call) => {
    const plain = plainListProject(cloneStarter());
    expect(parseServerActionSource(plain.files["actions.json"]).actions["tasks.list"].access).toBe("authenticated");
    call("tasks.create", "alice", { title: "Milk" });
    expect(call("tasks.list", "bob")).toHaveLength(1);
    expect(call("tasks.toggle", "bob", { id: 1 })).toBe(1);
  });
  run("tasks", (call) => {
    call("tasks.create", null, { title: "Milk" });
    expect(call("tasks.list", null)).toHaveLength(1);
    expect(call("tasks.toggle", null, { id: 1 })).toBe(1);
  });
});

test("notes and daily entries stay with their author", () => {
  run("notes", (call) => {
    call("notes.create", "alice", { title: "Test" });
    expect(call("notes.list", "bob")).toHaveLength(0);
    expect(call("notes.delete", "bob", { id: 1 })).toBe(0);
    expect(call("notes.list", "alice")).toHaveLength(1);
  });
  run("digest", (call) => {
    call("entries.add", "alice", { body: "Test" });
    expect(call("entries.list", "bob")).toHaveLength(0);
    expect(call("entries.list", "alice")).toHaveLength(1);
  });
});

test("only explicitly appointed administrators can read form messages or webhook events", () => {
  for (const id of ["form", "webhook"] as const) run(id, (call, db) => {
    if (id === "form") call("messages.send", null, { name: "Test", email: "test@example.test", message: "Hola" });
    else db.run("INSERT INTO events(external_id,title,received_at) VALUES ('evt','Hello',1)");
    const list = id === "form" ? "messages.list" : "events.list";
    expect(call(list, "alice")).toHaveLength(0);
    db.run("INSERT INTO admins VALUES ('alice')");
    expect(call(list, "alice")).toHaveLength(1);
    expect(call(list, "bob")).toHaveLength(0);
  });
});

test("members need an app role to moderate someone else's post", () => {
  run("members", (call, db) => {
    for (const name of ["alice", "bob"]) call("me.join", name, { displayName: name });
    call("posts.add", "alice", { body: "Hi" });
    expect(call("posts.remove", "bob", { id: 1 })).toBe(0);
    db.run("UPDATE profiles SET role='admin' WHERE user_id='bob'");
    expect(call("posts.remove", "bob", { id: 1 })).toBe(1);
  });
});

test("gallery visitors can browse and only members can post", () => {
  run("gallery", (call) => {
    const photo = { fileId: "file_a", title: "Hi" };
    expect(() => call("photos.add", null, photo)).toThrow();
    call("photos.add", "alice", photo);
    expect(call("photos.list", null)).toHaveLength(1);
    expect(call("photos.remove", "bob", { fileId: photo.fileId })).toBe(0);
  });
});
