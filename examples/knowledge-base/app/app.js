const byId = (id) => document.getElementById(id);
const pathInput = byId("path");
const markdownInput = byId("markdown");
const status = byId("status");
const account = byId("account");
const forms = [...document.querySelectorAll("form")];

async function submit(path, body, key = crypto.randomUUID()) {
  const response = await fetch(miniapp.page.url(path), {
    method: "POST",
    headers: { "content-type": "application/json", "idempotency-key": key },
    body: JSON.stringify(body),
  });
  if (response.status === 204) return null;
  const result = await response.json();
  if (!response.ok) throw new Error(result.error ?? result.message ?? "The request was refused.");
  return result;
}

async function saveNote(path, markdown) {
  const key = crypto.randomUUID();
  return submit("/api/notes", { path, markdown, key }, key);
}

async function loadNote(note) {
  const url = await miniapp.files.url(note.file_id);
  const response = await fetch(url);
  if (!response.ok) throw new Error("The note could not be opened.");
  pathInput.value = note.path;
  markdownInput.value = await response.text();
}

async function listNotes(terms = "") {
  const notes = terms
    ? await miniapp.actions.call("notes.search", { terms })
    : await miniapp.actions.call("notes.list");
  byId("notes").replaceChildren(...notes.map((note) => {
    const row = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = note.path;
    button.addEventListener("click", () => loadNote(note).catch(showError));
    row.append(button);
    return row;
  }));
}

function showError(error) {
  status.textContent = error.message;
}

function bindForm(id, run) {
  byId(id).addEventListener("submit", async (event) => {
    event.preventDefault();
    const buttons = forms.map((form) => form.querySelector("button"));
    for (const button of buttons) button.disabled = true;
    try {
      await run();
    } catch (error) {
      showError(error);
    } finally {
      for (const button of buttons) button.disabled = false;
    }
  });
}

bindForm("search", async () => {
  status.textContent = "";
  await listNotes(byId("terms").value.trim());
});

bindForm("editor", async () => {
  await saveNote(pathInput.value.trim(), markdownInput.value);
  status.textContent = "Note saved.";
  await listNotes();
});

bindForm("import-notes", async () => {
  const files = Array.from(byId("directory").files).filter((file) => file.name.endsWith(".md"));
  let imported = 0;
  try {
    for (const file of files) {
      status.textContent = `Importing ${imported + 1} of ${files.length}.`;
      await saveNote(file.webkitRelativePath || file.name, await file.text());
      imported += 1;
    }
    status.textContent = `Imported ${imported} Markdown files.`;
  } catch (error) {
    throw new Error(`Imported ${imported} of ${files.length}. ${error.message}`, { cause: error });
  } finally {
    await listNotes();
  }
});

bindForm("upload", async () => {
  const [upload] = byId("document").files;
  const file = await miniapp.files.upload(upload, { folder: "documents" });
  status.textContent = "Document uploaded.";
  if (!byId("scan").checked) return;
  const attempt = { idempotencyKey: crypto.randomUUID() };
  const result = await miniapp.functions.call("scan-document", { id: file.id }, attempt);
  status.textContent = result.status === 200
    ? `Text saved to ${result.data.path}.`
    : "The document contained no readable text.";
  await listNotes();
});

byId("new-note").addEventListener("click", () => {
  pathInput.value = "";
  markdownInput.value = "";
  pathInput.focus();
});

try {
  const signedIn = (await miniapp.auth.session()).role !== "anonymous";
  account.textContent = signedIn ? "Sign out" : "Sign in";
  account.hidden = false;
  account.addEventListener("click", async () => {
    if (!signedIn) return miniapp.auth.signIn();
    await miniapp.auth.signOut();
    location.reload();
  });
  byId("workspace").hidden = !signedIn;
  if (signedIn) await listNotes();
} catch (error) {
  showError(error);
}
