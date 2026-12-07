import {
  staffAction, staffSchema, staffSession,
  templateFiles, templateHelpers, templatePage, templateSignIn, templateStart, templateStatus,
} from "./shared";
import type { TemplateSource } from "./types";

const schema = `CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  external_id TEXT NOT NULL,
  title TEXT NOT NULL,
  repo TEXT NOT NULL DEFAULT '',
  received_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS events_external_id_unique ON events(external_id);

${staffSchema}`;

const actions = {
  version: 1,
  actions: {
    "github.receive": {
      kind: "mutation",
      access: "anonymous",
      http: {
        method: "POST",
        path: "/hooks/github",
        signature: { provider: "github", secret: "github_webhook" },
        fields: { id: "$.issue.node_id", title: "$.issue.title", repo: "$.repository.full_name" },
      },
      statement: "INSERT INTO events (external_id, title, repo, received_at) VALUES (?1, ?2, COALESCE(?3, ''), ?4) ON CONFLICT (external_id) DO NOTHING",
      bindings: [
        { source: "input", key: "id", type: "string", maxLength: 100 },
        { source: "input", key: "title", type: "string", maxLength: 200 },
        { source: "input", key: "repo", type: "string", maxLength: 200, nullable: true },
        { source: "kernel", field: "now" },
      ],
    },
    "events.list": {
      kind: "query",
      access: "authenticated",
      statement: "SELECT id, external_id, title, repo, received_at FROM events WHERE EXISTS (SELECT 1 FROM admins WHERE user_id = ?1) ORDER BY id DESC LIMIT 100",
      bindings: [{ source: "actor", field: "id" }],
    },
    "admins.me": staffAction,
  },
};

const html = templatePage({
  title: "Issue feed",
  purpose: "A webhook receiver. GitHub sends signed issue events to /hooks/github; the owner reads them here.",
  eyebrow: "Webhook",
  signInLabel: "Staff sign in",
  showSignIn: true,
}, `  <p class="ui-lede">Point a GitHub webhook for issue events at <code>/hooks/github</code> on this app, with the secret you save as <code>github_webhook</code> under Integrations. The Kernel checks every signature and drops a redelivery.</p>
  ${templateStatus}

  <section id="feed" hidden>
    <div class="ui-section-head"><span>Events</span><span>Only the accounts in admins see these</span></div>
    <div id="events" class="ui-list"></div>
  </section>`);

const script = `${templateHelpers}
async function start() {
${staffSession}
  $('#feed').hidden = !admin;
  if (!admin) return;
  const events = await miniapp.actions.call('events.list');
  $('#events').innerHTML = events.length ? events.map(event =>
    '<article class="ui-list-item"><div class="ui-list-main"><p>' + escapeHtml(event.title) + '</p><small>' + escapeHtml(event.repo || 'GitHub') + ' · ' + when(event.received_at) + '</small></div></article>'
  ).join('') : '<p class="ui-list-empty">No events yet. They arrive once the webhook is set up.</p>';
}

${templateSignIn}

${templateStart}
`;

export const webhookTemplate: TemplateSource = {
  id: "webhook",
  name: "Webhook receiver",
  sentence: "Another service sends signed events to the app; the owner reads them here.",
  visibility: "private",
  files: templateFiles(html, script, schema, actions),
};
