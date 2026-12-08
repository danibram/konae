import { appUiStyles, type AppUiVariant } from "./app-ui.generated";

export const templateVariant: AppUiVariant = "clean";

export function appStyles(extra = "", variant: AppUiVariant = templateVariant): string {
  return extra ? `${appUiStyles[variant]}\n${extra}\n` : appUiStyles[variant];
}

const templateStyles = appStyles();

export function templateFiles(html: string, script: string, schema: string, actions: object) {
  return {
    "index.html": html,
    "styles.css": templateStyles,
    "app.js": script,
    "schema.sql": schema,
    "actions.json": `${JSON.stringify(actions, null, 2)}\n`,
  };
}

type TemplatePage = {
  title: string;
  purpose: string;
  eyebrow: string;
  signInLabel?: string;
  showSignIn?: boolean;
  canSignOut?: boolean;
};

export function templatePage({ title, purpose, eyebrow, signInLabel = "Sign in", showSignIn, canSignOut }: TemplatePage, body: string): string {
  const signOut = canSignOut ? '<button id="sign-out" class="ui-button ui-button-sm" hidden>Sign out</button>' : "";
  return `
<title>${title}</title>
<main class="ui-page" data-purpose="${purpose}">
  <header class="ui-page-header">
    <div>
      <p class="ui-eyebrow">${eyebrow}</p>
      <h1 class="ui-title">${title}</h1>
    </div>
    <div class="ui-identity"><span id="identity"></span><button id="sign-in" class="ui-button ui-button-sm"${showSignIn ? "" : " hidden"}>${signInLabel}</button>${signOut}</div>
  </header>

${body}
</main>`;
}

export function addItemSource(item: "task" | "note", { showErrors = false } = {}): string {
  const name = item === "task" ? "Task" : "Note";
  const field = item === "task" ? "input" : "titleInput";
  const indent = showErrors ? "    " : "  ";
  return [
    `async function add${name}() {`,
    `  const title = ${field}.value.trim();`,
    "  if (!title) return;",
    ...(showErrors ? ["  try {", "    status.textContent = '';"] : []),
    `${indent}await miniapp.actions.call('${item}s.create', { title });`,
    `${indent}${field}.value = '';`,
    `${indent}await load${name}s();`,
    ...(showErrors ? ["  } catch (error) { showError(error); }"] : []),
    "}",
  ].join("\n");
}

export const templateStatus = '<p id="status" class="ui-status" role="status" aria-live="polite"></p>';
const templateSignIn = `$('#sign-in').addEventListener('click', async () => { await miniapp.auth.signIn(); await start(); });`;
const templateStart = `try { await start(); } catch (error) { showError(error); }`;

export const staffSchema = `CREATE TABLE IF NOT EXISTS admins (
  user_id TEXT PRIMARY KEY
);
`;

export const actorId = { source: "actor", field: "id" } as const;
export const kernelNow = { source: "kernel", field: "now" } as const;

export function queryWithActor(statement: string) {
  return { kind: "query", access: "authenticated", statement, bindings: [actorId] } as const;
}

export const staffAction = queryWithActor("SELECT count(*) AS admin FROM admins WHERE user_id = ?1");

export const templateSession = `  const session = await miniapp.auth.session();
  const signedIn = session.role !== 'anonymous';
  $('#identity').textContent = signedIn ? session.name : '';
  $('#sign-in').hidden = signedIn;`;

export function staffList(section: string, label: string, list: string): string {
  return `  <section id="${section}" hidden>
    <div class="ui-section-head"><span>${label}</span><span>Only the accounts in admins see these</span></div>
    <div id="${list}" class="ui-list"></div>
  </section>`;
}

const staffSession = `  const session = await miniapp.auth.session();
  $('#identity').textContent = session.role === 'anonymous' ? '' : session.name;
  $('#sign-in').hidden = session.role !== 'anonymous';
  const admin = session.role !== 'anonymous' && (await miniapp.actions.call('admins.me'))[0].admin > 0;`;

export const escapeHtmlSource = `function escapeHtml(value) {
  const entities = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  return String(value ?? '').replace(/[&<>"']/g, (char) => entities[char]);
}`;

const templateHelpers = `const $ = (selector) => document.querySelector(selector);
const statusLine = $('#status');

${escapeHtmlSource}

function when(ms) {
  return new Date(ms).toLocaleString();
}

function say(message, tone) {
  statusLine.textContent = message;
  if (tone) statusLine.dataset.tone = tone;
  else delete statusLine.dataset.tone;
}

function showError(error) {
  say(error instanceof Error ? error.message : String(error), 'danger');
}
`;

export function templateScript(setup: string, handlers = "", { signOut = false } = {}) {
  const signOutHandler = `$('#sign-out').addEventListener('click', async () => { await miniapp.auth.signOut(); await start(); });`;
  const accountHandlers = signOut ? `${templateSignIn}\n${signOutHandler}` : templateSignIn;
  return [`${templateHelpers}\n${setup}`, accountHandlers, handlers, templateStart].filter(Boolean).join("\n\n") + "\n";
}

type StaffListScript = {
  section: string;
  item: "message" | "event";
  titleField: string;
  detailExpression: string;
  empty: string;
};

export function staffListScript({ section, item, titleField, detailExpression, empty }: StaffListScript, handlers = "") {
  const list = `${item}s`;
  return templateScript(`async function start() {
${staffSession}
  $('#${section}').hidden = !admin;
  if (!admin) return;
  const ${list} = await miniapp.actions.call('${list}.list');
  $('#${list}').innerHTML = ${list}.length ? ${list}.map(${item} =>
    '<article class="ui-list-item"><div class="ui-list-main"><p>' + escapeHtml(${item}.${titleField}) + '</p><small>' + ${detailExpression} + ' · ' + when(${item}.received_at) + '</small></div></article>'
  ).join('') : '<p class="ui-list-empty">${empty}</p>';
}`, handlers);
}
