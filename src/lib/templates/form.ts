import {
  staffAction, staffSchema, staffSession,
  templateFiles, templateHelpers, templatePage, templateSignIn, templateStart, templateStatus,
} from "./shared";
import type { TemplateSource } from "./types";

const schema = `CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  email TEXT NOT NULL,
  body TEXT NOT NULL,
  received_at INTEGER NOT NULL
);

${staffSchema}`;

const actions = {
  version: 1,
  actions: {
    "messages.send": {
      kind: "mutation",
      access: "anonymous",
      statement: "INSERT INTO messages (name, email, body, received_at) VALUES (?1, ?2, ?3, ?4)",
      bindings: [
        { source: "input", key: "name", type: "string", maxLength: 120 },
        { source: "input", key: "email", type: "string", maxLength: 254 },
        { source: "input", key: "message", type: "string", maxLength: 4000 },
        { source: "kernel", field: "now" },
      ],
      notify: {
        to: "owner",
        subject: "New message from {input.name}",
        body: "{input.name} ({input.email}) wrote:\n{input.message}\nSign in to the app to read every message.",
      },
    },
    "messages.list": {
      kind: "query",
      access: "authenticated",
      statement: "SELECT id, name, email, body, received_at FROM messages WHERE EXISTS (SELECT 1 FROM admins WHERE user_id = ?1) ORDER BY id DESC LIMIT 100",
      bindings: [{ source: "actor", field: "id" }],
    },
    "admins.me": staffAction,
  },
};

const html = templatePage({
  title: "Write to us",
  purpose: "A public form. Anyone can send a message; the owner gets an email and reads them here.",
  eyebrow: "Get in touch",
  signInLabel: "Staff sign in",
  showSignIn: true,
}, `  <form id="message-form" class="ui-card ui-form">
    <label class="ui-field">Your name<input class="ui-input" id="name" maxlength="120" autocomplete="name" required></label>
    <label class="ui-field">Your email<input class="ui-input" id="email" type="email" maxlength="254" autocomplete="email" required></label>
    <label class="ui-field">Message<textarea class="ui-textarea" id="message" maxlength="4000" required></textarea></label>
    <button class="ui-button ui-button-primary" type="submit">Send</button>
  </form>
  ${templateStatus}

  <section id="inbox" hidden>
    <div class="ui-section-head"><span>Messages</span><span>Only the accounts in admins see these</span></div>
    <div id="messages" class="ui-list"></div>
  </section>`);

const script = `${templateHelpers}
async function start() {
${staffSession}
  $('#inbox').hidden = !admin;
  if (!admin) return;
  const messages = await miniapp.actions.call('messages.list');
  $('#messages').innerHTML = messages.length ? messages.map(message =>
    '<article class="ui-list-item"><div class="ui-list-main"><p>' + escapeHtml(message.body) + '</p><small>' + escapeHtml(message.name) + ' · ' + escapeHtml(message.email) + ' · ' + when(message.received_at) + '</small></div></article>'
  ).join('') : '<p class="ui-list-empty">No messages yet.</p>';
}

${templateSignIn}

$('#message-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  try {
    say('');
    await miniapp.actions.call('messages.send', { name: $('#name').value.trim(), email: $('#email').value.trim(), message: $('#message').value.trim() });
    event.target.reset();
    say('Sent. Thank you.', 'success');
    await start();
  } catch (error) { showError(error); }
});

${templateStart}
`;

export const formTemplate: TemplateSource = {
  id: "form",
  name: "Public form",
  sentence: "Anyone can send a message; the owner gets an email and reads them all here.",
  visibility: "public",
  files: templateFiles(html, script, schema, actions),
};
