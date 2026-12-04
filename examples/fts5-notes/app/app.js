const byId = (id) => document.getElementById(id);
const notes = byId("notes");
const terms = byId("terms");
const title = byId("title");
const body = byId("body");
const reading = byId("reading");
const readingMode = byId("reading-mode");
const status = byId("status");
const call = (name, input = {}) => miniapp.actions.call(name, input);

let openId;
let busy = false;

async function run(action) {
  if (busy) return;
  busy = true;
  status.textContent = "";
  try {
    await action();
  } catch (error) {
    status.textContent = error.message;
  } finally {
    busy = false;
  }
}

function listen(id, event, action) {
  byId(id).addEventListener(event, (message) => {
    message.preventDefault();
    void run(action);
  });
}

function element(tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}

function renderReading() {
  reading.replaceChildren(element("h2", title.value || "Untitled note"));
  for (const line of body.value.split("\n")) {
    const heading = /^(#{1,4})\s+(.+)$/.exec(line);
    if (heading) {
      reading.append(element("h" + Math.min(heading[1].length + 2, 6), heading[2]));
    } else if (line.trim()) {
      reading.append(element("p", line));
    }
  }
}

function setReading(enabled) {
  body.hidden = enabled;
  byId("editor").querySelector('label[for="body"]').hidden = enabled;
  reading.hidden = !enabled;
  readingMode.setAttribute("aria-pressed", String(enabled));
  readingMode.textContent = enabled ? "Edit Markdown" : "Reading view";
  if (enabled) renderReading();
}

function showNote(note) {
  openId = note?.id;
  title.value = note?.title ?? "";
  body.value = note?.body ?? "";
  setReading(false);
  for (const button of notes.querySelectorAll("button")) {
    button.setAttribute("aria-current", String(Number(button.dataset.id) === openId));
  }
}

async function listNotes() {
  const phrase = terms.value.trim();
  const items = phrase
    ? await call("notes.search", { query: '"' + phrase.replaceAll('"', '""') + '"' })
    : await call("notes.list");
  notes.replaceChildren(...items.map((note) => {
    const row = element("li", "");
    const button = element("button", note.title);
    button.type = "button";
    button.dataset.id = String(note.id);
    button.setAttribute("aria-current", String(note.id === openId));
    if (note.excerpt) button.append(element("small", note.excerpt));
    button.addEventListener("click", () => void run(async () => {
      const [current] = await call("notes.get", { id: note.id });
      showNote(current);
      if (!current) {
        await listNotes();
        status.textContent = "The hourly reset cleared this note.";
      }
    }));
    row.append(button);
    return row;
  }));
  const empty = byId("empty-list");
  empty.textContent = phrase ? "No matching notes." : "No notes yet.";
  empty.hidden = items.length > 0;
}

listen("search", "submit", listNotes);
listen("refresh", "click", async () => {
  if (openId !== undefined) {
    const [current] = await call("notes.get", { id: openId });
    if (!current) {
      openId = undefined;
      status.textContent = "The hourly reset cleared this note. Save to make a new copy.";
    }
  }
  await listNotes();
});
listen("seed-notes", "click", async () => {
  const { changes } = await call("notes.seed");
  terms.value = "";
  await listNotes();
  status.textContent = changes ? "Sample notes loaded." : "The sample notes are already loaded.";
});
listen("new-note", "click", () => {
  showNote();
  title.focus();
});
listen("editor", "submit", async () => {
  const draft = { title: title.value.trim(), body: body.value };
  if (!draft.title) throw new Error("Enter a note title.");
  if (openId === undefined) {
    const { lastInsertId } = await call("notes.create", draft);
    openId = lastInsertId;
  } else {
    await call("notes.update", { ...draft, id: openId });
  }
  await listNotes();
  status.textContent = "Note saved.";
});
listen("reading-mode", "click", () => setReading(reading.hidden));

await run(listNotes);
