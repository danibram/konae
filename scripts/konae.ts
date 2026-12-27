#!/usr/bin/env bun
import { currentSignupMode } from "../src/lib/module-state";
import { withScratchDirectory } from "./build-scratch";
import { chmod, cp, mkdir, mkdtemp, open, readFile, readdir, readlink, realpath, rename, rm, stat, symlink, writeFile } from "node:fs/promises";
import { existsSync, watch } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline/promises";
import { McpClient } from "../src/mcp/client";
import {
  DATA_FOLDER, DIST_FOLDER, KERNEL_VERSION, SERVER_FOLDER, SETTINGS_FILE, SOURCES_FOLDER, dataEntries, generatedFiles, gitignore,
  type AppSettings, type FolderEntry,
} from "../src/lib/app-folder";
import { describeSchemaChange, planProject, publishProject, readRelease, ReleaseOutcomeUnknown, type ConfirmSchema, type ReleasePlan } from "../src/deployments/release";
import { publishManagedLocal, type ManagedReleaseSelection } from "./managed-release";
import { styleTemplate } from "../src/lib/templates/design";
import { type ProjectTemplates } from "./project-templates";
import { errorMessage, type AppEvent, type ReadRecord } from "./events";
import { localResetSummary, readReplyFile, readReplyInput, resolveScenarioPath, runScenario, ScenarioRefusal, testCalls, testControls, testReply, testSchedule } from "./local-test";
import { PULL_DIRECTORY, describePulled, downloadPackage, exists, extractVerifiedPulledData, pullLocal, readPulled, type Pulled } from "./pull";
import { writeFolderEntries } from "./package-files";
import { pushData } from "./push";
import {
  ACTION_CONTRACT_FILE, ACTION_CONTRACT_MARKDOWN, ACTION_CONTRACT_SCHEMA_FILE,
  actionContractSchema, generateActionContract, renderActionContractMarkdown, serializeActionContract,
  type ActionContract,
} from "../src/lib/action-contract";
import { checkHostname, type DomainRules } from "../src/lib/domain-name";
import { sourcesUseCalls, sourcesUseHttp } from "../src/lib/module-use";
import { folderFileEntries } from "../src/lib/source-files";
import { checkSourceFiles, skippedName } from "../src/lib/source-rules";
import { checkArtifact, checkRelease } from "../src/lib/size";
import { ACTION_TYPES_FILE, renderActionTypes } from "../src/lib/action-types";
import { defaultModuleStates } from "../src/lib/app-folder";
import { verifyServerFolder } from "../src/kernel/functions";
import { exportProjectInventory, folderArchiveEntries } from "../src/lib/export-project-inventory";
import { assetBundle, assetEntries, checkAssetReferences, readAssets } from "./project-assets";
import { exportArtifactEntries } from "./konae-export";
import { requirePortableTypeConfig } from "./portable-type-config";
import { folderBuildCandidate, rebuildBeforeReuse } from "./folder-build-candidate";
import { resolveBuildRecipe } from "./build-recipe";
import { settingsDigest } from "./settings-digest";
import { matchesSourceRevisionScope, sourceRevisionScope } from "./source-revision";
import { createSourceDirectories, fingerprintSourceTree, readSourceTree } from "./source-tree";
import { requireTestKernel } from "./test-kernel";
import { buildLocal as executeLocalBuild, type LocalBuildOptions } from "./build-local";
import { importWithLocalKernel, observeLocalKernel, rehearsePulledSnapshot } from "./rehearse";
import { devSnapshots } from "./dev-snapshot";
import { readFolderAssets, templatesAsset, type EmbeddedResources } from "./cli-assets";

const candidateRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const toolRoot = existsSync(path.join(candidateRoot, "kernel-rs/Cargo.toml")) ? candidateRoot : undefined;
const embeddedResources = (globalThis as typeof globalThis & { __KONAE_RESOURCES__?: EmbeddedResources }).__KONAE_RESOURCES__;
let shutdownSignalCode: number | undefined;
type Project = { id: string; name: string; slug: string; manifest: Record<string, unknown>; files?: Record<string, string> };


type Config = { url?: string; project: Project; contactEmail?: string; modules?: AppSettings["modules"]; settings?: AppSettings };
type SignupMode = "open" | "invitation" | "allowlist";
export type SignupPolicy = { mode: SignupMode; allowlist: string[]; passkeys?: boolean };

const SIGNUP_MODES: readonly SignupMode[] = ["open", "invitation", "allowlist"];
const MODE_LABELS: Record<SignupMode, string> = { open: "Open", invitation: "Invitation only", allowlist: "Allowlist" };

export const INIT_SIGNUP_POLICY = { mode: "invitation" } as const;


export function manifestSignupPolicy(manifest: Record<string, unknown>): SignupPolicy | undefined {
  const value = manifest.signupPolicy as { mode?: unknown; allowlist?: unknown; passkeys?: unknown } | undefined;
  if (value === undefined) return undefined;
  if (!value || typeof value !== "object" || !SIGNUP_MODES.includes(currentSignupMode(value.mode) as SignupMode)) {
    throw Error('konae.json signupPolicy.mode must be "open", "invitation" or "allowlist".');
  }
  const allowlist = value.allowlist ?? [];
  if (!Array.isArray(allowlist) || !allowlist.every((entry) => typeof entry === "string")) {
    throw Error("konae.json signupPolicy.allowlist must be a list of emails and @domains.");
  }
  if (value.passkeys !== undefined && typeof value.passkeys !== "boolean") {
    throw Error("konae.json signupPolicy.passkeys must be true or false.");
  }
  return { mode: currentSignupMode(value.mode) as SignupMode, allowlist, ...(value.passkeys ? { passkeys: true } : {}) };
}

function describePolicy(policy: SignupPolicy) {
  return policy.mode === "allowlist" ? `Allowlist (${policy.allowlist.join(", ") || "empty"})` : MODE_LABELS[policy.mode] + (policy.passkeys ? " with passkey-only accounts" : "");
}

export function signupPolicyWarning(wanted: SignupPolicy, current: SignupPolicy): string | undefined {
  const entries = (policy: SignupPolicy) => policy.allowlist.map((entry) => entry.trim().toLowerCase()).filter(Boolean).sort().join("\n");
  if (wanted.mode === current.mode && !wanted.passkeys === !current.passkeys && (wanted.mode !== "allowlist" || entries(wanted) === entries(current))) return undefined;
  return `konae.json asks for signup ${describePolicy(wanted)}, but this app has ${describePolicy(current)}. A publish sets the policy only on the first release and never changes who may join afterwards. Change it in the editor's Settings > Access > Users, or use module_set on auth with a credential that holds manage_users.`;
}


export function loginScopes(args: string[]) {
  return ["read", "write", "publish",
    ...(args.includes("--manage-users") ? ["manage_users"] : []),
    ...(args.includes("--export-data") ? ["export_data"] : [])];
}


export const INIT_TEMPLATES = ["tasks", "notes", "members", "form", "webhook", "digest", "gallery"] as const;


const DEV_SESSION = ".konae/dev.json";


export const NO_INSTALLATION = "No installation to talk to. Pass --url <installation URL>, or run login in this folder, which saves the one it signed in to. login --browser signs in through the browser without a password.";


export const DOMAIN_NEEDS_DEPLOYMENT = "Name the Deployment with --deployment <id>, or with --dir <folder> whose konae.json carries its id. project_inspect shows the ID.";


export const SERVER_COMMANDS = ["owner-code-create", "owner-code-list", "owner-code-revoke", "owner-account-suspend", "owner-account-resume", "owner-dashboard-grant", "owner-dashboard-revoke", "restore", "reconcile", "files-migrate", "files-reconcile"];


export function serverCommandMessage(command: string) {
  return `${command} is a command of the konae server binary, not of this CLI. Run KONAE_DATA_DIR=data/kernel-local kernel-rs/target/debug/konae ${command} for bun run dev:local, or docker compose exec --user konae kernel konae ${command} under Compose.`;
}

export const HELP = `Usage: konae <command> [options]

login     --dir <folder> --url <installation URL> [--browser [--no-open]] [--manage-users] [--export-data]
          [--verify-from <mailbox.jsonl>]
          --browser prints an address and opens it, unless --no-open. Open it in a browser on this
          machine, sign in as the owner and allow access within 5 minutes. No password reaches the
          terminal. It saves the OAuth token returned by the installation, usually valid for 24 hours
          and capped at one hour when the installation uses Clerk.
          Without --browser, reads KONAE_EMAIL and KONAE_PASSWORD, and asks for either one that is unset
          when there is a terminal. KONAE_INVITATION_CODE creates the account with an operator's
          invitation code, and KONAE_SETUP_KEY creates the first owner.
          Saves a 24-hour token with read, write and publish in <folder>/.konae/credentials.json.
          KONAE_URL sets the default installation URL for login; otherwise it uses http://localhost:4173.
          Each flag adds that permission: inviting app users and exporting live data.
          On a Kernel that verifies email, creating the account sends a link; --verify-from reads it from
          a development mailbox on this machine and sets KONAE_PASSWORD, for loopback Kernels only.
init      --dir <empty folder> [--name <name>] [--template <id>]
          [--design-system neutral|refugio|linear|pasaje] [--accent '#RRGGBB']
          Writes konae.json, app/, compose.yaml, .env.example, .gitignore, AGENTS.md, action-contract.md,
          actions.d.ts, package.json, tsconfig.json and scripts/build.mjs, scripts/static-artifact.mjs,
          scripts/local-builder.mjs and scripts/runtime.js. Build writes dist/. It needs no
          credential and no Kernel, and the first publish registers the project.
          Templates: ${INIT_TEMPLATES.join(", ")}.
dev       --dir <folder> [--port 8796] [--events-port 8797] [--reset] [--confirm-schema <confirmation>]
          Builds dist/ on this computer with the Bun version of the build guest. It runs the matching
          kernel binary on the folder, with data/ as its data. From a checkout it uses that Kernel and
          builds it with Cargo if absent.
          The compiled CLI downloads its matching Kernel and verifies SHA256SUMS, unless
          KONAE_KERNEL_BIN names a local binary. The Kernel checks the folder as a release. Its email,
          notices and invitations included, goes to <folder>/.konae/kernel/mail-testbox.jsonl.
          An app whose Signup Policy is not open and that holds no account gets one invited at
          test@example.com, and dev prints the link that opens it.
          A file over 2 MiB is refused as on a Kernel; KONAE_FILE_MAX_BYTES raises that limit.
          A declared app/build.json or a custom root package script selects the local npm build.
          Install dependencies before building an app that imports packages.
          It sets and prints a local value for each signing secret actions.json names, and serves a
          page of what the app did (email, calls, scheduled runs, Signals) on the next port.
          --reset imports the data pull exported into data/, after a backup, or empties data/ when there is none.
          A schema change that loses data is refused; --confirm-schema applies the plan it names.
          Writes actions.d.ts, which types miniapp.actions.call.
sql       --dir <folder> [--prod] [--url <installation URL>] ("<statement>" | --file <file.sql>)
          Runs SQL on data/database.sqlite with the kernel binary's sql command. Only --prod reaches the
          published Deployment, through database_execute.
events    --dir <folder> [--follow] [--json] [--days 7] [--prod]
          Lists what the app did besides answer its page: email, calls to other services, scheduled
          runs, routes and Signals, oldest first. Locally an email shows its recipient and text,
          because nothing is sent. --json prints one object per line and --follow keeps printing.
          Only --prod reads the published Deployment.
test      --dir <folder> status|calls|reply <call-id>|schedule <action>|intake <source>|scenario <file>
          Reads local test state, accepts a staged file with --path and --file, supplies a JSON reply,
          runs a paused schedule, or consumes ordered response steps. It never targets production.
pull      --dir <folder> [--url <installation URL>]
          Downloads app/, assets/, dist/, konae.json settings and data into <folder>/.konae/pull. Needs login
          --export-data. Use --data-only to refresh data without changing sources or their base markers.
          It replaces local sources and settings only when their saved digests match; otherwise it
          stages published files and preserves local edits. dev --reset imports pulled data after a backup.
          A pending pull blocks push until that import finishes.
schema    fingerprint --dir <folder> [--data] [--json]
          Prints the fingerprint of app/schema.sql, or data/database.sqlite with --data.
          Reads structure only and does not start the app or change its data.
rehearse  --dir <folder> [--confirm-schema <confirmation>]
          Runs the Kernel's data import with the current app/, settings and build against the data
          snapshot in .konae/pull, in a scratch folder. It reports candidate and baseline digests without changing data/.
push      --dir <folder> [--url <installation URL>] [--yes] [--confirm-schema <confirmation>]
          Replaces published data with <folder>/data: database, accounts, files and Usage. Import a
          pending pull with dev --reset first.
          Rows are never merged. Without --yes it prints rows here against published rows and sends
          nothing. With it, the app goes into maintenance, the import backs up the published data
          first and prints the backup's id, and maintenance ends, on failure too.
build     --dir <folder> [--standard] [--offline] [--jsonl]
          Builds pages and Functions in a disposable Linux guest. npm uses public packages with a
          lock. Hooks and the build run offline. --offline also requires cached tools and packages.
          --standard refuses app/build.json. --jsonl streams records to stdout, with one result.
          --remote [--url <installation URL>] requests a build for review on the installation.
          Use it with --jsonl to read the reviewed build reference and artifact digest.
contract  --dir <folder> [--out <folder>]   Writes action-contract.json, its schema, action-contract.md and
          actions.d.ts, which types miniapp.actions.call.
publish   --dir <folder> [--url <installation URL>] [--plan [--json]] [--confirm-schema <confirmation>]
          [--build-ref <ref> --reviewed-artifact-digest <sha256>]
          Publishes assets/ beside the build at /assets/. An absent directory keeps the current
          assets. An empty one clears them. The 256 MiB assets quota is separate from dist/.
          Publishes to --url or the installation login saved. It builds a standard app in the guest of
          konae build, or sends the last guest build of the same sources. Set each signing secret
          with secret set first. The Kernel changes the database to what schema.sql states. A
          change that drops a table or a column, or changes a column's type, prints its plan and
          asks; without a terminal, pass the plan's confirmation. --plan prepares a remote plan
          without applying it or saving publish markers; --json prints the plan as JSON.
conform   --url <app URL> --contract <file> [--token <app session>] [--key <API key>]
          [--secret <name>=<value>] [--inputs <file>]
          Calls every action and checks the answers against the contract. It runs each mutation once,
          so point it at a test Deployment.
export    --dir <folder> --out <empty folder> [--with-data]
          Writes konae.json, app/, assets/, dist/, server/ when present and generated developer files.
          Published folders retain their built version even when editable sources are ahead.
          --with-data adds the published app's data/ and needs a credential from
          login --export-data. Secrets never go with it.
domain    [--deployment <id>] [--set <hostname> | --clear] [--dir <folder>] [--url <installation URL>]
          Shows, sets or clears the app's custom domain. --deployment defaults to the id in
          <folder>/konae.json, which is the Deployment's ID. --set prints the TXT record that proves
          you control the hostname; run it again once the record is at your DNS provider.
hostname  [--deployment <id>] [--set <name>] [--dir <folder>] [--url <installation URL>]
          Shows the generated address Konae gave the app, or moves it to <name>.<app suffix>. The old
          name redirects to the new one and stays the app's. --deployment defaults as for domain.
secret    set <name> --dir <folder> [--use route|call|google] [--url <installation URL>]
          Sets one of the project's secrets. It reads the value from stdin, or asks for it without
          showing it on a terminal, so the value never sits in argv or shell history. Then it reads
          the name back with secrets_list. google_client_id and google_client_secret take use google.
          secret list --dir <folder> lists each secret's name and use, never its value.
tool      <name> ['<json arguments>'] [--stdin <key>] [--dir <folder>] [--url <installation URL>]
          Calls one tool of the owner's MCP and prints its answer as JSON. The arguments are one JSON
          object and default to {}. --stdin <key> reads that argument from standard input, so a
          secret's value stays off the command line. A refusal prints the tool's own words.

init, build, contract and dev need no credential, nor do sql and events without --prod or export without --with-data.
conform takes the app's own credentials as flags. Every other command but login reads it from
<folder>/.konae/credentials.json or KONAE_MCP_TOKEN, and talks to --url or the installation login saved in that file.
The installation URL is the editor's origin: http://localhost:4173 under bun run dev:local,
http://app.localhost:8080 under Compose.`;

function endpoint(url: string) { return new URL("/mcp", url).href; }
async function json<T>(filename: string): Promise<T> { return JSON.parse(await readFile(filename, "utf8")); }


export const VERIFY_BY_LINK = "This installation verifies email, so the account waits for the link sent to your address. Open it, choose KONAE_PASSWORD as the password, then run login again with the same KONAE_EMAIL and KONAE_PASSWORD and without the code or key, which are used now. On a Kernel on this machine, run login with --verify-from <its data folder>/mailbox.jsonl to do both in one step.";


export function isLoopbackUrl(url: string) {
  const host = new URL(url).hostname.replace(/^\[|\]$/g, "");
  return host === "localhost" || host.endsWith(".localhost") || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
}


type MailboxJson = { to?: string; scope?: string; purpose?: string; link?: string };

function mailboxEntries(mailbox: string, seen = 0): MailboxJson[] {
  return mailbox.split("\n").filter(Boolean).slice(seen).map((line) => {
    try { return JSON.parse(line) as MailboxJson; } catch { return {}; }
  });
}

export function creatorVerificationToken(mailbox: string, email: string, seen = 0): string | undefined {
  const message = mailboxEntries(mailbox, seen)
    .filter((item) => item.scope === "creator" && item.purpose === "verification" && item.to?.toLowerCase() === email.toLowerCase() && item.link)
    .at(-1);
  return message ? new URLSearchParams(new URL(message.link!).hash.slice(1)).get("verification") ?? undefined : undefined;
}

async function mailboxLines(file: string) {
  return (await readFile(file, "utf8").catch(() => "")).split("\n").filter(Boolean).length;
}


export async function waitForMailbox<T>(file: string, pick: (mailbox: string) => T | undefined, seconds = 15): Promise<T | undefined> {
  for (const deadline = Date.now() + seconds * 1000; Date.now() < deadline; await Bun.sleep(200)) {
    const found = pick(await readFile(file, "utf8").catch(() => ""));
    if (found !== undefined) return found;
  }
}


async function verifyFromMailbox(url: string, file: string, email: string, password: string, seen: number) {
  const token = await waitForMailbox(file, (mailbox) => creatorVerificationToken(mailbox, email, seen));
  if (token) return fetch(new URL("/_konae/owner/verify", url), {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ token, password }) });
  throw Error(`No verification link for ${email} reached ${file} within 15 seconds. Check that this is the mailbox of the Kernel at ${url}, which writes one when KONAE_MAIL_TRANSPORT=development.`);
}

export const TEST_ACCOUNT_EMAIL = "test@example.com";

export function invitationLink(mailbox: string, email: string, seen = 0): string | undefined {
  return mailboxEntries(mailbox, seen)
    .filter((item) => item.purpose === "invitation" && item.scope !== "creator" && item.to?.toLowerCase() === email.toLowerCase() && item.link)
    .at(-1)?.link;
}

export async function holdsAppAccounts(kernel: Pick<LocalKernel, "run">) {
  const listed = JSON.parse(await kernel.run(["users"])) as { users?: unknown[] };
  return (listed.users?.length ?? 0) > 0;
}

export async function inviteTestAccount(kernel: Pick<LocalKernel, "run">, mailbox: string, seconds = 15): Promise<{ line?: string; failed?: string }> {
  if (await holdsAppAccounts(kernel)) return {};
  const seen = await mailboxLines(mailbox);
  try { await kernel.run(["invite", TEST_ACCOUNT_EMAIL]); } catch (error) { return { failed: errorMessage(error) }; }
  const link = await waitForMailbox(mailbox, (text) => invitationLink(text, TEST_ACCOUNT_EMAIL, seen), seconds);
  return link
    ? { line: `Test account: open ${link} and choose a password.` }
    : { failed: `The invitation for ${TEST_ACCOUNT_EMAIL} did not reach ${mailbox} within ${seconds} seconds.` };
}

async function login(url: string, email: string, password: string, admission: { code?: string; setupKey?: string } = {}, scopes = ["read", "write", "publish"], verifyFrom?: string): Promise<string> {
  if (verifyFrom && !isLoopbackUrl(url)) throw Error(`--verify-from reads a development mailbox on this machine, so it works only with a Kernel on localhost or 127.0.0.1, not ${new URL(url).host}.`);
  let response = await fetch(new URL("/_konae/owner/login", url), {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ email, password }) });
  const seen = verifyFrom ? await mailboxLines(verifyFrom) : 0;
  if (!response.ok && (admission.code || admission.setupKey)) response = await fetch(new URL("/_konae/owner/signup", url), {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ email, password, ...admission }),
  });
  if (response.status === 202 && verifyFrom) response = await verifyFromMailbox(url, verifyFrom, email, password, seen);
  if (response.status === 202) throw Error(VERIFY_BY_LINK);
  if (!response.ok) throw Error((await response.json()).error ?? "Owner sign-in failed.");
  const cookie = response.headers.get("set-cookie")?.split(";")[0];
  if (!cookie) throw Error("Owner sign-in returned no session.");
  const client = new McpClient(endpoint(url), { fetch: (input, init) => {
    const headers = new Headers(init?.headers); headers.set("cookie", cookie);
    return fetch(input, { ...init, headers });
  } });
  const token = await client.call<{ token: string }>("token_create", { scopes, ttlSeconds: 86400 });
  await fetch(new URL("/_konae/owner/logout", url), { method: "POST", headers: { cookie } });
  return token.token;
}

export const BROWSER_LOGIN_TIMEOUT_MS = 5 * 60_000;

function base64url(bytes: Uint8Array) {
  return Buffer.from(bytes).toString("base64url");
}

function openBrowser(url: string) {
  const command = process.platform === "darwin" ? ["open", url] : process.platform === "win32" ? ["cmd", "/c", "start", "", url] : ["xdg-open", url];
  try { Bun.spawn(command, { stdin: "ignore", stdout: "ignore", stderr: "ignore" }).exited.catch(() => {}); } catch {  }
}

export async function browserLogin(url: string, scopes: string[], options: { open?: boolean; timeoutMs?: number; print?: (line: string) => void; openUrl?: (url: string) => void } = {}): Promise<{ token: string; expiresIn: number }> {
  const print = options.print ?? console.log;
  const timeoutMs = options.timeoutMs ?? BROWSER_LOGIN_TIMEOUT_MS;
  const discovered = await fetch(new URL("/.well-known/oauth-protected-resource", url)).catch(() => undefined);
  if (!discovered?.ok) throw Error(`${url} offers no owner sign-in (${discovered ? `/.well-known/oauth-protected-resource answered ${discovered.status}` : "it did not answer"}). Pass --url with the address that serves the editor, not an app's.`);
  const { resource, authorization_servers: servers } = await discovered.json() as { resource: string; authorization_servers: string[] };
  const metadata = await fetch(new URL("/.well-known/oauth-authorization-server", servers?.[0] ?? url)).then((response) => response.json()) as { issuer: string; authorization_endpoint: string; token_endpoint: string; registration_endpoint: string };

  const verifier = base64url(crypto.getRandomValues(new Uint8Array(32)));
  const challenge = base64url(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))));
  const state = base64url(crypto.getRandomValues(new Uint8Array(24)));
  let settle!: { resolve(code: string): void; reject(error: Error): void };
  const answered = new Promise<string>((resolve, reject) => { settle = { resolve, reject }; });
  const page = (status: number, text: string) => new Response(`<!doctype html><meta charset=utf-8><title>konae login</title><p>${text}</p>`, { status, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } });
  const listener = Bun.serve({
    hostname: "127.0.0.1", port: 0, fetch(request) { const callback = new URL(request.url);
      if (callback.pathname !== "/callback") return page(404, "Nothing here.");
      if (callback.searchParams.get("state") !== state) return page(400, "This sign-in does not belong to the konae login waiting in the terminal. Start the sign-in from the address that login printed.");
      const iss = callback.searchParams.get("iss");
      if (iss && iss !== metadata.issuer) return page(400, `This answer came from ${iss}, not ${metadata.issuer}, so login ignored it.`);
      const error = callback.searchParams.get("error");
      const code = callback.searchParams.get("code");
      if (error || !code) {
        settle.reject(Error(`The installation refused the sign-in: ${callback.searchParams.get("error_description") ?? error ?? "it sent no code"}. Run login --browser again.`));
        return page(400, "The sign-in was refused. The terminal says why.");
      }
      settle.resolve(code);
      return page(200, "Signed in. Close this tab and go back to the terminal.");
    } });
  const redirectUri = `http://127.0.0.1:${listener.port}/callback`;
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const registered = await fetch(metadata.registration_endpoint, {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ client_name: "konae CLI", redirect_uris: [redirectUri], token_endpoint_auth_method: "none" }),
    });
    if (registered.status === 429) throw Error(`This address registered too many sign-in clients in the last hour, so the installation refused another. Try login --browser again in ${Math.ceil(Number(registered.headers.get("retry-after") ?? 3600) / 60)} minutes.`);
    const client = await registered.json() as { client_id?: string; error_description?: string };
    if (!registered.ok || !client.client_id) throw Error(`The installation refused to register this login: ${client.error_description ?? registered.status}.`);
    const authorize = new URL(metadata.authorization_endpoint);
    for (const [key, value] of Object.entries({
      response_type: "code", client_id: client.client_id, redirect_uri: redirectUri, scope: scopes.join(" "),
      state, code_challenge: challenge, code_challenge_method: "S256", resource,
    })) authorize.searchParams.set(key, value);
    print(`Open this address in a browser on this machine, sign in as the owner and allow access:\n\n  ${authorize.href}\n\nWaiting up to ${Math.round(timeoutMs / 60_000)} minutes.`);
    if (options.open !== false) (options.openUrl ?? openBrowser)(authorize.href);
    const timeout = new Promise<never>((_, reject) => { timer = setTimeout(() => reject(Error(`Nobody finished the sign-in within ${Math.round(timeoutMs / 60_000)} minutes, so login saved nothing. Run login --browser again.`)), timeoutMs); });
    const code = await Promise.race([answered, timeout]);
    const exchanged = await fetch(metadata.token_endpoint, {
      method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "authorization_code", code, client_id: client.client_id, redirect_uri: redirectUri, resource, code_verifier: verifier }),
    });
    const token = await exchanged.json() as { access_token?: string; expires_in?: number; error_description?: string };
    if (!exchanged.ok || !token.access_token) throw Error(`The installation refused to issue the token: ${token.error_description ?? exchanged.status}. Run login --browser again.`);
    return { token: token.access_token, expiresIn: token.expires_in ?? 3600 };
  } finally {
    clearTimeout(timer);
    listener.stop(true);
  }
}

export const SECRET_USES = ["route", "call", "google"] as const;

export function pipedSecret(text: string) {
  return text.replace(/\r?\n$/, "");
}

export async function setSecret(client: Pick<McpClient, "call">, projectId: string, name: string, value: string, use?: string) {
  await client.call("secret_set", { projectId, name, value, ...(use ? { use } : {}) });
  const listed = await client.call<{ secrets: { name: string; use: string; updatedAt: number }[] }>("secrets_list", { projectId });
  const secret = listed.secrets.find((item) => item.name === name);
  if (!secret) throw Error(`secret_set answered, but secrets_list does not list ${name}. Run secret list to see what the project holds.`);
  return `Set ${name} on ${projectId} for use ${secret.use} at ${new Date(secret.updatedAt).toISOString()}. secrets_list lists it and never returns its value.`;
}

function lifetimeLabel(seconds: number) {
  return seconds % 3600 === 0 ? `${seconds / 3600}-hour` : `${Math.round(seconds / 60)}-minute`;
}

async function installationCredentials(root: string, requestedUrl?: string): Promise<{ url: string; token: string }> {
  const saved = await json<{ token?: string; url?: string }>(path.join(root, ".konae/credentials.json")).catch(() => undefined);
  const url = requestedUrl ?? saved?.url;
  if (!url) throw Error(NO_INSTALLATION);
  const explicitToken = process.env.KONAE_MCP_TOKEN;
  if (explicitToken) return { url, token: explicitToken };
  if (!saved?.token || !saved.url || endpoint(saved.url) !== endpoint(url)) {
    throw Error("No saved credential for this installation. Run konae login --browser with its --url, or set KONAE_MCP_TOKEN for that installation.");
  }
  return { url, token: saved.token };
}

export function appDir(root: string) { return path.join(root, SOURCES_FOLDER); }

export async function readSettings(root: string): Promise<AppSettings> {
  try { return await json<AppSettings>(path.join(root, SETTINGS_FILE)); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") throw Error(`No konae.json in ${root}. Run init there, or name the app folder with --dir.`);
    throw error;
  }
}

export function configOf(settings: AppSettings, url?: string): Config {
  return {
    ...(url ? { url } : {}),
    settings,
    ...(settings.contactEmail ? { contactEmail: settings.contactEmail } : {}),
    modules: defaultModuleStates(settings.modules),
    project: { id: settings.id, name: settings.name, slug: settings.slug, manifest: { ...settings.manifest, visibility: settings.visibility, signupPolicy: settings.signupPolicy } },
  };
}

export async function buildLocal(root: string, options: LocalBuildOptions = {}) {
  return executeLocalBuild(root, options, {
    resources: folderResources, typeScriptLibs: embeddedResources?.typeScriptLibs });
}

/** Builds for the local Kernel with the Bun version that the guest uses. */
async function buildForDevelopment(root: string, settings: AppSettings) {
  const source = await readSourceTree(appDir(root), settings.sourceEncodings);
  checkSourceFiles(source);
  const { nativeBunTools } = await import("./native-bun");
  return executeLocalBuild(root, { development: true, settings, source }, {
    resources: folderResources, typeScriptLibs: embeddedResources?.typeScriptLibs, tools: await nativeBunTools(root, source) });
}

/** With customBuild false, an app with its own recipe uses its last build. */
export type ReleaseBuild = (root: string, options: { settings?: AppSettings; customBuild?: false }) => ReturnType<typeof buildLocal>;

/** Builds what leaves this computer. A standard app builds in the guest. */
const buildForRelease: ReleaseBuild = async (root, options) => {
  const source = await readSourceTree(appDir(root), options.settings?.sourceEncodings);
  checkSourceFiles(source);
  const { producers } = await resolveBuildRecipe(root, source, {});
  if (producers.pages === "recipe") return buildLocal(root, { ...options, source });
  const { guestReleaseBuild } = await import("./guest-build-cli");
  const build = await guestReleaseBuild(root);
  const assets = await readAssets(root);
  // A publish without assets/ keeps the published files, which only the Kernel can check.
  if (assets || options.customBuild !== false) checkAssetReferences(build.artifact, assets);
  return build;
};

async function productionRequirements(root: string, confirmation?: string | null) {
  const requirements = confirmation ? [`Pass --confirm-schema ${confirmation} when applying this database change.`] : [];
  try {
    const actions = (JSON.parse(await readFile(path.join(appDir(root), "actions.json"), "utf8")) as { actions?: Record<string, { http?: { signature?: { secret?: string } }; auth?: { secret?: string } }> }).actions ?? {};
    const secrets = new Set<string>();
    for (const action of Object.values(actions)) {
      if (action.http?.signature?.secret) secrets.add(action.http.signature.secret);
      if (action.auth?.secret) secrets.add(action.auth.secret);
    }
    for (const name of [...secrets].sort()) requirements.push(`Set signing secret ${name} on the production app before its signed route or call runs.`);
  } catch {  }
  return requirements;
}

export async function publishLocal(root: string, config: Config, token: string, warn: (message: string) => void = console.warn, confirm: ConfirmSchema = keepData, planOnly = false, review?: ManagedReleaseSelection, build: ReleaseBuild = buildForRelease) {
  const installation = config.url;
  if (!installation) throw Error(NO_INSTALLATION);
  const initialModules = config.modules ?? defaultModuleStates();
  const initialSignInMethods = config.settings?.signInMethods?.includes("passkey") ? config.settings.signInMethods : undefined;
  const client = new McpClient(endpoint(installation), { token });
  if (review) {
    return publishManagedLocal({ root, installation, projectId: config.project.id, client, review, warn, confirm, planOnly, productionRequirements });
  }
  const wanted = manifestSignupPolicy(config.project.manifest);
  const { signupPolicy: _, runtime: _runtime, ...manifest } = config.project.manifest;
  const project = { ...config.project, manifest };
  const publishedSettingsDigest = config.settings && settingsDigest(config.settings);
  const marker = await json<{ sourcesRevision: number; installation?: string; projectId?: string }>(path.join(root, ".konae/source-revision.json")).catch(() => undefined);
  const scopedMarker = matchesSourceRevisionScope(marker, installation, project.id) ? marker : undefined;
  const prepared = await build(root, { customBuild: false, settings: config.settings });
  const assets = await readAssets(root);
  const sourcePayload = prepared.source;
  checkSourceFiles(sourcePayload);
  checkArtifact(prepared.artifact);
  const identity = { id: project.id, name: project.name, slug: project.slug, manifest: project.manifest };
  const initialSignupPolicy = wanted;
  checkRelease(new TextEncoder().encode(JSON.stringify({ project: identity, visibility: manifest.visibility ?? "private", artifact: prepared.artifact, ...(prepared.serverArtifact ? { serverArtifact: prepared.serverArtifact } : {}), ...(initialSignupPolicy ? { initialSignupPolicy } : {}), initialSignInMethods, ...(config.contactEmail ? { contactEmail: config.contactEmail } : {}), initialModules })));
  let first = false;
  const fingerprint = await fingerprintSourceTree(sourcePayload);
  const request = {
    project,
    prepare: async () => {
      const remote = await client.call<{ deployment?: { id: string } | null; sourcesRevision: number; assets?: Record<string, string> }>("project_inspect", { projectId: project.id, ...(assets && { includeAssets: true }) });
      first = !remote.deployment;
      return {
        assets: await assetBundle(assets, remote.assets),
        sources: sourcePayload, visibility: manifest.visibility ?? "private", artifact: prepared.artifact, serverArtifact: prepared.serverArtifact,
        initialSignupPolicy: first ? wanted : undefined, contactEmail: first ? config.contactEmail : undefined,
        initialModules: first ? initialModules : undefined,
        initialSignInMethods: first ? initialSignInMethods : undefined,
        observedSourcesRevision: scopedMarker?.sourcesRevision ?? (first && remote.sourcesRevision === 0 ? 0 : undefined),
      };
    },
    onCancelFailed: (error: unknown) => warn(`Could not release the upload: ${errorMessage(error)}`),
    onPlan: (plan: ReleasePlan) => {
      if (plan.firstRelease && plan.url) warn(firstReleaseAddress(plan.url, project.id));
    } };
  if (planOnly) {
    const report = {
      target: { projectId: project.id, projectName: project.name, installation },
      sourceDigest: fingerprint.sourceDigest,
      artifactDigest: createHash("sha256").update(JSON.stringify(prepared.serverArtifact ? { artifact: prepared.artifact, serverArtifact: prepared.serverArtifact } : prepared.artifact)).digest("hex"),
    };
    const listed = await client.call<{ projects: { project: { id: string } }[] }>("projects_list", {});
    if (!listed.projects.some(({ project: remoteProject }) => remoteProject.id === project.id)) {
      return {
        ...report,
        sourceRevision: { observed: null, planned: null },
        plan: { mode: "local-first-release", ...(assets && { assets: { files: assets.files.length, bytes: assets.files.reduce((sum, entry) => sum + entry.size, 0) } }) },
        expiresAt: null,
        productionRequirements: ["This project is not registered on the installation. A normal publish will register it and create its first Deployment.", ...await productionRequirements(root)],
      };
    }
    const { plan, observedSourcesRevision } = await planProject(client, request);
    return {
      ...report,
      sourceRevision: { observed: observedSourcesRevision ?? null, planned: plan.expectedSourcesRevision },
      plan,
      expiresAt: new Date(plan.expiresAt).toISOString(),
      productionRequirements: await productionRequirements(root, plan.schema?.confirmation) };
  }
  const stateDir = path.join(root, ".konae");
  const published = await publishProject<{ id: string; url: string }>(client, {
...request, confirm, async onApplying(plan) { await mkdir(stateDir, { recursive: true });
      await writeFile(path.join(stateDir, "release-plan.json"), JSON.stringify(plan, null, 2), { mode: 0o600 });
    } });
  const { plan } = published;
  const observed = published.sourcesRevision === null
    ? await readRelease<{ id: string; url: string }>(client, plan)
      .catch((cause) => { throw new ReleaseOutcomeUnknown(plan, cause); })
    : { receipt: published.receipt, sourcesRevision: published.sourcesRevision };
  if (!observed) throw new ReleaseOutcomeUnknown(plan, "Konae has no confirmed receipt for this plan yet.");
  const { receipt, sourcesRevision } = observed;
  try {
    await mkdir(stateDir, { recursive: true });
    const marker = {
      ...sourceRevisionScope(installation, project.id), sourcesRevision, ...fingerprint,
      assetsDigest: assets?.digest, settingsDigest: publishedSettingsDigest };
    await writeFile(path.join(stateDir, "source-revision.json"), JSON.stringify(marker, null, 2), { mode: 0o600 });
    await writeFile(path.join(stateDir, "published.json"), JSON.stringify(receipt, null, 2));
  } catch (error) {
    warn(`Konae returned a release receipt for ${receipt.url}, but the local release records in ${stateDir} could not be saved: ${errorMessage(error)}`);
  }
  if (!first && Object.keys(config.modules ?? {}).length > 0) {
    warn("konae.json modules apply only to the first publish. This release keeps the Deployment's module state. Read it with modules_read and change it with module_set.");
  }
  if (!first && config.project.manifest.visibility === "public" && (receipt as { manifest?: { visibility?: string } }).manifest?.visibility === "private") {
    warn("konae.json asks for a public app, but this app is private and stays private. A publish never opens a private app. Change it in the editor's Settings > Access > Rules, or use module_set on auth with options { visibility: \"public\" } and a credential that holds manage_users.");
  }
  if (!first && wanted) {
    const inspected = await client.call<{ deployment?: { signupPolicy?: { mode: SignupMode; allowlist?: string[]; passkeys?: boolean } } | null }>("project_inspect", { projectId: project.id }).catch(() => undefined);
    const current = inspected?.deployment?.signupPolicy;
    const warning = current?.mode && signupPolicyWarning(wanted, { ...current, mode: currentSignupMode(current.mode), allowlist: current.allowlist ?? [] });
    if (warning) warn(warning);
  }
  if (!first && config.contactEmail) {
    const current = await client.call<{ contactEmail: string | null }>("contact_email_read", { projectId: project.id }).catch((error) => {
      warn(`Publish succeeded, but contact_email_read failed: ${errorMessage(error)}`);
      return undefined;
    });
    if (current && current.contactEmail?.trim().toLowerCase() !== config.contactEmail.trim().toLowerCase()) {
      warn(`The app folder asks for contact email ${config.contactEmail}, but this app has ${current.contactEmail ?? "none"}. A publish keeps the app's contact email after its first release. Change it with contact_email_set.`);
    }
  }
  return Object.assign(receipt, { first });
}


export const firstReleaseAddress = (url: string, id: string) =>
  `This first release names the app ${url}, and every later release keeps that name. To use another name under the same suffix, run konae hostname --deployment ${id} --set <name> before you register Google sign-in or share links.`;

export async function hostnameLocal(client: Pick<McpClient, "call">, deploymentId: string, set?: string): Promise<string[]> {
  if (set === undefined) {
    const { generatedUrl } = await client.call<{ generatedUrl: string }>("domain_read", { projectId: deploymentId });
    return [`This app answers at ${generatedUrl}.`];
  }
  const current = await client.call<{ deployment?: { hostname: string } | null }>("project_inspect", { projectId: deploymentId });
  const moved = await client.call<{ url: string; changed: boolean; previousHostnames: string[]; googleCallback: string }>("hostname_set", { projectId: deploymentId, name: set, expected: current.deployment?.hostname });
  if (!moved.changed) return [`This app already answers at ${moved.url}.`];
  return [
    `This app now answers at ${moved.url}. ${moved.previousHostnames.at(-1)} redirects there with a 308 and stays this app's.`,
    `App users sign in again on the new name. If the app offers Google sign-in, add ${moved.googleCallback} to its Google client's redirect URIs. Give the new address to any service that calls the app's HTTP routes.`,
  ];
}

async function keepData() { return false; }

export function confirmOnTerminal(accepted?: string): ConfirmSchema {
  return async (change) => {
    for (const line of describeSchemaChange(change)) console.log(line);
    if (accepted !== undefined) return accepted === change.confirmation;
    if (!process.stdin.isTTY) {
      console.log(`To apply it, run the command again with --confirm-schema ${change.confirmation}`);
      return false;
    }
    const prompt = createInterface({ input: process.stdin, output: process.stdout });
    try { return /^y(?:es)?$/i.test((await prompt.question("Apply this change? [y/N] ")).trim()); } finally { prompt.close(); }
  };
}

export type PromptInput = {
  isTTY?: boolean; setRawMode?(on: boolean): unknown; resume(): unknown; pause(): unknown; setEncoding?(encoding: string): unknown;
  on(event: "data", listener: (chunk: string) => void): unknown; off(event: "data", listener: (chunk: string) => void): unknown;
};

export function readSecret(question: string, input: PromptInput = process.stdin, output: { write(text: string): unknown } = process.stdout): Promise<string> {
  return new Promise((resolve, reject) => {
    let typed = "";
    output.write(question);
    const finish = (cancelled: boolean) => {
      input.off("data", onData);
      input.setRawMode?.(false);
      input.pause();
      output.write("\n");
      if (cancelled) reject(Error("Cancelled.")); else resolve(typed);
    };
    const onData = (chunk: string) => {
      for (const character of chunk) {
        if (character === "\r" || character === "\n") return finish(false);
        if (character === "\u0003" || character === "\u0004") return finish(true);
        if (character === "\u007f" || character === "\b") typed = typed.slice(0, -1);
        else if (character >= " ") typed += character;
      }
    };
    input.setEncoding?.("utf8");
    input.setRawMode?.(true);
    input.on("data", onData);
    input.resume();
  });
}

export async function askOnTerminal(question: string, secret: boolean): Promise<string> {
  if (secret) return readSecret(question);
  const prompt = createInterface({ input: process.stdin, output: process.stdout });
  try { return await prompt.question(question); } finally { prompt.close(); }
}

export async function loginCredentials(env: Record<string, string | undefined>, terminal: { isTTY?: boolean }, ask: (question: string, secret: boolean) => Promise<string> = askOnTerminal) {
  let email = env.KONAE_EMAIL; let password = env.KONAE_PASSWORD;
  if (terminal.isTTY) {
    email ||= (await ask("Email: ", false)).trim();
    if (email) password ||= await ask(`Password for ${email}: `, true);
  }
  if (!email || !password) throw Error("Set KONAE_EMAIL and KONAE_PASSWORD, or run login --browser to sign in through the browser without them. To create the account, also set KONAE_INVITATION_CODE, or KONAE_SETUP_KEY for the first owner.");
  return { email, password };
}

async function folderFiles(root: string, settings: AppSettings) {
  const read = (file: string) => readFile(path.join(appDir(root), file), "utf8").catch(() => "");
  const publishedServer = await readFile(path.join(root, "server/manifest.json"), "utf8").catch(() => "");
  let hasFunctions = false;
  if (publishedServer) {
    const manifest = JSON.parse(publishedServer) as { manifest?: { functions?: Record<string, unknown> } };
    hasFunctions = Object.keys(manifest.manifest?.functions ?? {}).length > 0;
  }
  return generatedFiles({
    settings, actionsSource: await read("actions.json") || '{"version":1,"actions":{}}', schemaSource: await read("schema.sql"), functionsSource: await read("functions.json") || undefined,
    hasFunctions,...await folderResources() });
}

const folderResources = async () => embeddedResources ?? readFolderAssets((file) => readFile(path.join(toolRoot!, file), "utf8"));

function writeEntries(root: string, entries: FolderEntry[]) {
  function* entriesToWrite() {
    for (const entry of entries) {
      if (entry.path !== ".gitignore" || !existsSync(path.join(root, entry.path))) yield entry;
    }
  }
  return writeFolderEntries(root, entriesToWrite());
}

export async function exportLocal(root: string, output: string, remote?: { url: string; token: string }, build: ReleaseBuild = buildForRelease) {
  await assertEmptyFolder(output);
  const settings = await readSettings(root);
  if (remote) {
    const client = new McpClient(endpoint(remote.url), { token: remote.token });
    const published = await client.call<{ deployment?: { id: string } | null }>("project_inspect", { projectId: settings.id });
    if (!published.deployment) throw Error("Publish the app before exporting its data, or leave out --with-data.");
    return withScratchDirectory(mkdtemp(path.join(tmpdir(), "konae-export-")), async (scratch) => {
      const { files, folderFile } = await downloadPackage(client, published.deployment.id, scratch);
      if (!folderFile) throw Error("The export has no app folder download.");
      const archiveEntries = folderArchiveEntries(new Uint8Array(await readFile(folderFile)));
      const entries: FolderEntry[] = [...archiveEntries];
      for (const { name, file } of files) entries.push(...dataEntries(name, new Uint8Array(await readFile(file))));
      const inventory = exportProjectInventory(entries, await folderResources());
      const server = archiveEntries.filter(entry => entry.path.startsWith(`${SERVER_FOLDER}/`))
        .map(({ path, contents }) => [path.slice(SERVER_FOLDER.length + 1), contents] as const);
      await verifyServerFolder(Object.fromEntries(server));
      await writeEntries(output, inventory.entries);
      await createSourceDirectories(output, inventory.settings.directories);
      return { output, data: true };
    });
  }
  const source = await readSourceTree(appDir(root), settings.sourceEncodings);
  const { candidateDigest, directories } = await folderBuildCandidate(root, source, settings);
  const usesLastBuild = settings.released || (await resolveBuildRecipe(root, source, {})).producers.pages === "recipe";
  if (usesLastBuild && !settings.released) {
    await requirePortableTypeConfig(root, source, message => console.warn(`${message} The root configuration stays in this folder.`));
  }
  const artifacts = usesLastBuild ? await exportArtifactEntries(root, candidateDigest, settings) : (await build(root, { settings })).entries;
  if (!artifacts) throw Error(rebuildBeforeReuse);
  const exportSettings = { ...settings, directories, sourceEncodings: source.encodings };
  const inventory = exportProjectInventory([
    { path: SETTINGS_FILE, contents: `${JSON.stringify(exportSettings, null, 2)}\n` },
...folderFileEntries(source),...artifacts, ...await assetEntries(await readAssets(root))], await folderResources());
  await writeEntries(output, inventory.entries);
  await createSourceDirectories(output, directories);
  return { output, data: false };
}

export async function writeContract(root: string, out = root) {
  const read = async (file: string) => readFile(path.join(appDir(root), file), "utf8");
  let project: { id: string; name: string } | undefined;
  try {
    const settings = await json<AppSettings>(path.join(root, SETTINGS_FILE));
    project = { id: settings.id, name: settings.name };
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
  }
  let actionsSource: string;
  try { actionsSource = await read("actions.json"); } catch { throw Error(`No actions.json in ${appDir(root)}.`); }
  const schemaSource = await read("schema.sql").catch(() => "");
  const { contract, warnings } = generateActionContract({ actionsSource, schemaSource, project });
  await mkdir(out, { recursive: true });
  await writeFile(path.join(out, ACTION_CONTRACT_FILE), serializeActionContract(contract));
  await writeFile(path.join(out, ACTION_CONTRACT_SCHEMA_FILE), `${JSON.stringify(actionContractSchema, null, 2)}\n`);
  await writeFile(path.join(out, ACTION_CONTRACT_MARKDOWN), renderActionContractMarkdown(contract));
  await writeActionTypes(out, contract);
  return { contract, warnings, file: path.join(out, ACTION_CONTRACT_FILE) };
}

export async function writeActionTypes(out: string, contract: ActionContract) {
  const file = path.join(out, ACTION_TYPES_FILE);
  const text = renderActionTypes(contract);
  if (await readFile(file, "utf8").catch(() => undefined) !== text) await writeFile(file, text);
}

export async function ignoreInGit(root: string, entries: string[]) {
  const file = path.join(root, ".gitignore");
  let current = "";
  try { current = await readFile(file, "utf8"); } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
  const present = new Set(current.split(/\r?\n/).map((line) => line.trim().replace(/^\//, "").replace(/\/$/, "")));
  const missing = entries.filter((entry) => !present.has(entry.replace(/\/$/, "")));
  if (missing.length === 0) return;
  const separator = current && !current.endsWith("\n") ? "\n" : "";
  await writeFile(file, `${separator}${missing.join("\n")}\n`, { flag: "a" });
}

function slugOf(name: string) {
  return name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "") || "app";
}

export async function initLocal(root: string, options: { name?: string; template?: string; designSystem?: string; accent?: string } = {}) {
  const templates = embeddedResources?.templates ?? await readFile(path.join(toolRoot!, templatesAsset), "utf8");
  const all = JSON.parse(templates) as ProjectTemplates;
  const born = all.templates[options.template ?? all.default];
  if (!born) throw Error(`Unknown template ${options.template}. Choose one of: ${INIT_TEMPLATES.join(", ")}.`);
  born.files["styles.css"] = styleTemplate(born.files["styles.css"], options);
  await assertEmptyFolder(root);
  const name = options.name ?? "My app";
  for (const [filename, source] of Object.entries(born.files)) {
    const target = path.resolve(appDir(root), filename);
    if (!target.startsWith(path.resolve(appDir(root)) + path.sep)) throw Error("Invalid template path.");
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, source, { flag: "wx" });
  }
  const modules = defaultModuleStates();
  if (Object.values(born.files).some((source) => /miniapp\s*\.\s*files/.test(source))) modules.files = { on: true, fileAccess: null };
  if (sourcesUseHttp(born.files)) modules.http = { on: true };
  if (sourcesUseCalls(born.files)) modules.calls = { on: true };
  const settings: AppSettings = {
    id: `app_${crypto.randomUUID()}`, name, slug: slugOf(name), visibility: born.visibility,
    signupPolicy: { mode: INIT_SIGNUP_POLICY.mode, allowlist: [] }, signInMethods: ["password"], kernel: KERNEL_VERSION, modules, manifest: { version: 1 },
  };
  await writeFile(path.join(root, SETTINGS_FILE), `${JSON.stringify(settings, null, 2)}\n`, { flag: "wx" });
  await writeEntries(root, await folderFiles(root, settings));
  await ignoreInGit(root, gitignore.trim().split("\n"));
  return settings;
}

export type LocalKernel = { binary: string; env: Record<string, string | undefined>; data: string; mailbox: string; run(args: string[], input?: string): Promise<string> };

async function localStateSummary(root: string) {
  return localResetSummary(await json<unknown>(path.join(root, ".konae/local-state.json")).catch(() => undefined));
}

const LOCAL_FILES_QUOTA = String(1024 ** 4);

async function resolveLocalKernel(options: { build?: boolean } = {}) {
  let binary = process.env.KONAE_KERNEL_BIN ? path.resolve(process.env.KONAE_KERNEL_BIN) : toolRoot ? path.join(toolRoot, "kernel-rs/target/debug/kernel") : "";
  if (!process.env.KONAE_KERNEL_BIN && toolRoot && options.build !== false && !existsSync(binary)) {
    console.error("Building the Kernel with cargo. The first build takes about a minute.");
    const compilation = Bun.spawn(["cargo", "build", "--manifest-path", path.join(toolRoot, "kernel-rs/Cargo.toml"), "-p", "kernel"], { stdout: "inherit", stderr: "inherit" });
    if (await compilation.exited !== 0) throw Error("Could not build the Kernel. Install Rust, or set KONAE_KERNEL_BIN to a kernel binary built from this checkout.");
  }
  if (!process.env.KONAE_KERNEL_BIN && !existsSync(binary)) binary = await downloadKernel(KERNEL_VERSION);
  if (!existsSync(binary)) throw Error(`No kernel binary at ${binary}. Run dev once, or set KONAE_KERNEL_BIN.`);
  const capabilities = await requireTestKernel(binary);
  return { binary, capabilities };
}

export async function fingerprintLocal(root: string, data = false): Promise<string> {
  const { binary, capabilities } = await resolveLocalKernel();
  if (capabilities.schemaTransforms !== 1) throw Error("This Kernel does not support schema fingerprints. Update the Kernel or set KONAE_KERNEL_BIN to a compatible binary.");
  const file = path.join(root, data ? "data/database.sqlite" : "app/schema.sql");
  const child = Bun.spawn([binary, "schema", "fingerprint", data ? "--database" : "--schema", file], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [code, output, error] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  if (code !== 0) throw Error(error.trim().replace(/^Error: /, "") || "Could not fingerprint the schema.");
  const answer = JSON.parse(output) as { fingerprint?: unknown };
  if (typeof answer.fingerprint !== "string" || !/^sha256:[a-f0-9]{64}$/.test(answer.fingerprint)) throw Error("Kernel returned an invalid schema fingerprint.");
  return answer.fingerprint;
}

export async function localKernel(root: string, settings: AppSettings, options: { port?: string; confirmSchema?: string; build?: boolean } = {}): Promise<LocalKernel> {
  const { binary } = await resolveLocalKernel(options);
  const data = path.join(root, ".konae/kernel");
  const link = path.join(data, "apps", settings.id);
  await mkdir(path.dirname(link), { recursive: true });
  if (await readlink(link).catch(() => undefined) === undefined) await symlink(root, link, "dir");
  await ignoreInGit(root, [".konae/"]);
  const port = options.port ?? "8796";
  const env: Record<string, string | undefined> = {
    ...Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("KONAE_") && !name.startsWith("VITE_"))),
    ...Object.fromEntries(Object.entries(process.env).filter(([name]) => [
      "KONAE_FUNCTIONS_RUNNER", "KONAE_FUNCTIONS_RUNNER_KIND", "KONAE_FUNCTIONS_DEVELOPMENT", "KONAE_FUNCTIONS_CGROUP",
      "KONAE_FUNCTIONS_UID", "KONAE_FUNCTIONS_GID", "KONAE_FUNCTIONS_PREPARER",
      "KONAE_FUNCTIONS_WASM_CACHE", "KONAE_FUNCTIONS_WASM_CACHE_BYTES",
      "KONAE_FUNCTIONS_TIMEOUT_MS", "KONAE_DOCUMENTS_TYPST_BIN", "KONAE_OCR_LANGUAGES",
      "KONAE_OCR_PDFINFO_BIN", "KONAE_OCR_PDFTOTEXT_BIN", "KONAE_OCR_PDFTOPPM_BIN", "KONAE_OCR_TESSERACT_BIN",
      "KONAE_OTLP_TRACES_ENDPOINT", "KONAE_OTLP_TRACES_HEADERS", "KONAE_OTLP_TRACES_SAMPLE_RATE",
      "KONAE_TRUSTED_PROXIES",
    ].includes(name))),
    KONAE_BIND: "127.0.0.1", KONAE_DATA_DIR: data, KONAE_KERNEL_PORT: port,
    KONAE_PUBLIC_ORIGIN: `http://localhost:${port}`, KONAE_HOST_SUFFIX: "localhost",
    KONAE_EXECUTION_MODE: "test",

    KONAE_MAIL_TRANSPORT: "development",

    KONAE_FILES_QUOTA_BYTES: process.env.KONAE_FILES_QUOTA_BYTES || LOCAL_FILES_QUOTA,
    ...(process.env.KONAE_FILE_MAX_BYTES ? { KONAE_FILE_MAX_BYTES: process.env.KONAE_FILE_MAX_BYTES } : {}),

    ...(process.env.KONAE_SCHEDULE_MIN_SECONDS ? { KONAE_SCHEDULE_MIN_SECONDS: process.env.KONAE_SCHEDULE_MIN_SECONDS } : {}),
...(options.confirmSchema ? { KONAE_CONFIRM_SCHEMA: options.confirmSchema } : {}) };
  const run = async (args: string[], input?: string) => {
    const mutatesTestState = args[0] === "test" && ["reply", "schedule", "intake"].includes(args[1]);
    const release = mutatesTestState ? await acquireLocalControlLock(root) : undefined;
    let child: ReturnType<typeof Bun.spawn> | undefined;
    let interrupted: "SIGINT" | "SIGTERM" | undefined;
    const onSignal = (signal: "SIGINT" | "SIGTERM") => {
      interrupted = signal;
      shutdownSignalCode = signal === "SIGINT" ? 130 : 143;
      process.exitCode = shutdownSignalCode;
      child?.kill(signal);
    };
    const onSigint = () => onSignal("SIGINT");
    const onSigterm = () => onSignal("SIGTERM");
    if (mutatesTestState) {
      process.once("SIGINT", onSigint);
      process.once("SIGTERM", onSigterm);
    }
    try {
      child = Bun.spawn([binary, ...args, "--app", settings.id], { env, stdin: input === undefined ? "ignore" : new Blob([input]), stdout: "pipe", stderr: "pipe" });
      const [code, output, error] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
      if (interrupted) throw Error(`Local ${args[1]} control stopped by ${interrupted}.`);
      if (code !== 0) throw Error(error.trim().replace(/^Error: /, "") || `kernel ${args[0]} stopped with ${code}.`);
      return output;
    } finally {
      await release?.();
      if (mutatesTestState) {
        process.removeListener("SIGINT", onSigint);
        process.removeListener("SIGTERM", onSigterm);
      }
    }
  };
  return { binary, env, data, mailbox: path.join(data, "mail-testbox.jsonl"), run };
}

const KERNEL_RELEASE = "https://github.com/danibram/konae/releases/download";

export async function downloadKernel(version: string): Promise<string> {
  const os = process.platform === "darwin" ? "darwin" : process.platform === "linux" ? "linux" : undefined;
  const arch = process.arch === "arm64" ? "arm64" : process.arch === "x64" ? "x64" : undefined;
  if (!os || !arch) throw Error(`No Kernel binary is published for ${process.platform}/${process.arch}. Set KONAE_KERNEL_BIN to a compatible kernel.`);
  const name = `kernel-${version}-${os}-${arch}`;
  const cache = process.env.KONAE_CACHE_DIR ?? path.join(process.env.XDG_CACHE_HOME ?? path.join(process.env.HOME ?? tmpdir(), ".cache"), "konae");
  const directory = path.join(cache, "kernels", version);
  const binary = path.join(directory, name);
  const sumsFile = path.join(directory, "SHA256SUMS");
  const valid = async () => {
    try {
      const expected = (await readFile(sumsFile, "utf8")).split("\n").map((line) => line.trim().split(/\s+/)).find(([, file]) => file === name)?.[0];
      if (!expected) return false;
      return createHash("sha256").update(await readFile(binary)).digest("hex") === expected;
    } catch { return false; }
  };
  if (await valid()) return binary;
  await mkdir(directory, { recursive: true });
  const url = `${KERNEL_RELEASE}/v${version}`;
  const [sumsResponse, binaryResponse] = await Promise.all([fetch(`${url}/SHA256SUMS`), fetch(`${url}/${name}`)]);
  if (!sumsResponse.ok) throw Error(`Could not download ${name} checksums from ${url} (HTTP ${sumsResponse.status}). Set KONAE_KERNEL_BIN to a kernel binary from Konae ${version}.`);
  if (!binaryResponse.ok) throw Error(`Could not download ${name} from ${url} (HTTP ${binaryResponse.status}). Set KONAE_KERNEL_BIN to a kernel binary from Konae ${version}.`);
  const sums = await sumsResponse.text();
  const expected = sums.split("\n").map((line) => line.trim().split(/\s+/)).find(([, file]) => file === name)?.[0];
  if (!expected || !/^[a-f0-9]{64}$/i.test(expected)) throw Error(`SHA256SUMS from ${url} has no valid entry for ${name}.`);
  const bytes = new Uint8Array(await binaryResponse.arrayBuffer());
  const actual = createHash("sha256").update(bytes).digest("hex");
  if (actual !== expected.toLowerCase()) throw Error(`${name} failed SHA-256 verification. Expected ${expected}, got ${actual}.`);
  const temporary = `${binary}.download-${crypto.randomUUID()}`;
  await writeFile(temporary, bytes, { flag: "wx" });
  try {
    await writeFile(sumsFile, sums);
    await chmod(temporary, 0o755);
    await rename(temporary, binary);
  } finally {
    await rm(temporary, { force: true });
  }
  return binary;
}

export async function setDevSecrets(root: string, kernel: Pick<LocalKernel, "run">) {
  let actions: Record<string, { http?: { signature?: { secret?: string } }; auth?: { secret?: string } }>;
  try { actions = JSON.parse(await readFile(path.join(appDir(root), "actions.json"), "utf8")).actions ?? {}; } catch { return []; }
  const wanted = new Map<string, "route" | "call">();
  for (const action of Object.values(actions)) {
    if (typeof action?.http?.signature?.secret === "string") wanted.set(action.http.signature.secret, "route");
    if (typeof action?.auth?.secret === "string") wanted.set(action.auth.secret, "call");
  }
  if (wanted.size === 0) return [];
  const held = new Set((JSON.parse(await kernel.run(["secret", "list"])) as { secrets?: { name: string }[] }).secrets?.map((secret) => secret.name));
  const lines: string[] = [];
  for (const [name, use] of wanted) {
    if (held.has(name)) continue;
    const value = `whsec_${Buffer.from(crypto.getRandomValues(new Uint8Array(24))).toString("base64")}`;
    await kernel.run(["secret", "set", name, "--use", use], value);
    lines.push(`Set the secret ${name} of the local app to ${value}. Sign local requests with it; the published app keeps its own.`);
  }
  return lines;
}

export function kernelRecord(kernel: Pick<LocalKernel, "run">): ReadRecord {
  return async ({ from, to }) => JSON.parse(await kernel.run(["events", "--from", from, "--to", to]));
}

export function acquireLocalLifecycleLock(root: string) {
  return acquireLocalLock(path.join(root, ".konae/lifecycle.lock"), (file, pid) => pid
    ? `A local Kernel process (pid ${pid}) holds ${file}. Stop it before resetting app data.`
    : `A local lifecycle lock at ${file} needs operator recovery. Check that no konae dev process is running, then remove the stale lock.`);
}

export function acquireLocalControlLock(root: string) {
  return acquireLocalLock(path.join(root, ".konae/control.lock"), (file, pid) => pid
    ? `A local test control or reset (pid ${pid}) holds ${file}. Wait for it to finish before running another test control or reset.`
    : `A local control lock at ${file} needs operator recovery. Check that no local test control or reset is running, then remove the stale lock.`);
}

async function acquireLocalLock(file: string, ownerMessage: (file: string, pid?: number) => string) {
  await mkdir(path.dirname(file), { recursive: true });
  const handle = await open(file, "wx", 0o600).catch(async (error: unknown) => {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    const owner = await json<{ pid?: number }>(file).catch(() => undefined);
    throw Error(ownerMessage(file, owner?.pid && processExists(owner.pid) ? owner.pid : undefined));
  });
  try {
    try { await handle.writeFile(JSON.stringify({ pid: process.pid, at: Date.now() })); }
    finally { await handle.close(); }
  } catch (error) {
    await rm(file, { force: true }).catch(() => {});
    throw error;
  }
  return () => rm(file, { force: true });
}

function processExists(pid: number) {
  try { process.kill(pid, 0); return true; }
  catch (error) { return (error as NodeJS.ErrnoException).code === "EPERM"; }
}

type LocalResetRecord = { snapshotId: string; executionId: string; packageId?: string; resetAt: number; backup: string; callsRetired: number; mailRetired: number };

export async function resetData(root: string, kernel: Pick<LocalKernel, "run" | "data">, pulled: Pulled | undefined, confirmSchema?: string, options: { lockHeld?: boolean } = {}) {
  const releaseLifecycle = options.lockHeld ? undefined : await acquireLocalLifecycleLock(root);
  let releaseControl: (() => Promise<void>) | undefined;
  try {
    releaseControl = await acquireLocalControlLock(root);
    const executionId = crypto.randomUUID();
    const snapshotId = pulled?.snapshotId ?? crypto.randomUUID();
    const backup = path.join(root, ".konae/backups", `local-reset-${executionId}`);
    await snapshotLocalState(root, kernel.data, backup);
    try {
      if (pulled) {
        const importRoot = path.join(root, ".konae", `reset-import-${executionId}`);
        let imported: { backup?: { id?: string } };
        try {
          await extractVerifiedPulledData(root, importRoot, pulled);
          imported = JSON.parse(await kernel.run(["import", importRoot, ...(confirmSchema ? ["--confirm-schema", confirmSchema] : [])])) as { backup?: { id?: string } };
        } finally { await rm(importRoot, { recursive: true, force: true }); }
        if (!imported.backup?.id) throw Error("The Kernel imported the data without returning its backup record.");
      } else {
        await emptyReset(root);
      }
      const effects = JSON.parse(await kernel.run(["test", "reset-effects"])) as { callsRetired: number; mailRetired: number };
      if (!Number.isSafeInteger(effects.callsRetired) || !Number.isSafeInteger(effects.mailRetired)) throw Error("The Kernel returned an invalid test reset-effects result.");
      if (pulled) await writeFile(path.join(root, IMPORTED_MARKER), JSON.stringify({ packageId: pulled.manifest.packageId, snapshotId, executionId }));
      const record: LocalResetRecord = { snapshotId, executionId, ...(pulled ? { packageId: pulled.manifest.packageId } : {}), resetAt: Date.now(), backup, callsRetired: effects.callsRetired, mailRetired: effects.mailRetired };
      await writeFile(path.join(root, ".konae/local-state.json"), JSON.stringify(record, null, 2), { mode: 0o600 });
      return record;
    } catch (error) {
      try { await restoreLocalState(root, kernel.data, backup); }
      catch (restoreError) { throw Error(`Reset failed (${errorMessage(error)}); restoring its data and delivery queues also failed (${errorMessage(restoreError)}). Backup ${backup} remains available.`); }
      throw error;
    }
  } finally {
    await releaseControl?.();
    await releaseLifecycle?.();
  }
}

const localQueueDatabases = ["mail-test.sqlite", "mail.sqlite", "calls.sqlite"].flatMap((name) =>
  ["", "-wal", "-shm", "-journal"].map((suffix) => name + suffix));
const IMPORTED_MARKER = ".konae/pull-imported.json";
const localResetMarkers = [IMPORTED_MARKER, ".konae/local-state.json"];

async function snapshotLocalState(root: string, kernelData: string, backup: string) {
  await mkdir(path.join(backup, "queues"), { recursive: true });
  const data = path.join(root, DATA_FOLDER);
  if (await exists(data)) await cp(data, path.join(backup, DATA_FOLDER), { recursive: true, errorOnExist: true });
  const queueFiles: string[] = [];
  for (const file of [...localQueueDatabases, "mail-testbox.jsonl"]) {
    const source = path.join(kernelData, file);
    if (!await exists(source)) continue;
    await cp(source, path.join(backup, "queues", file));
    queueFiles.push(file);
  }
  for (const marker of localResetMarkers) {
    if (await exists(path.join(root, marker))) await cp(path.join(root, marker), path.join(backup, path.basename(marker)));
  }
  await writeFile(path.join(backup, "snapshot.json"), JSON.stringify({ createdAt: Date.now(), dataPresent: await exists(data), queueFiles }, null, 2), { mode: 0o600 });
}

async function restoreLocalState(root: string, kernelData: string, backup: string) {
  const data = path.join(root, DATA_FOLDER);
  const staged = path.join(root, `.data-restore-staged-${crypto.randomUUID()}`);
  const record = JSON.parse(await readFile(path.join(backup, "snapshot.json"), "utf8")) as { dataPresent: boolean; queueFiles: string[] };
  if (record.dataPresent) await cp(path.join(backup, DATA_FOLDER), staged, { recursive: true, errorOnExist: true });
  if (await exists(data)) await rm(data, { recursive: true, force: true });
  if (record.dataPresent) await rename(staged, data);
  for (const file of localQueueDatabases) await rm(path.join(kernelData, file), { force: true });
  for (const file of record.queueFiles) await cp(path.join(backup, "queues", file), path.join(kernelData, file));
  for (const marker of localResetMarkers) {
    const destination = path.join(root, marker);
    const source = path.join(backup, path.basename(marker));
    if (await exists(source)) await cp(source, destination);
    else await rm(destination, { force: true });
  }
}

async function emptyReset(root: string) {
  const data = path.join(root, DATA_FOLDER);
  const staged = path.join(root, `.data-reset-staged-${crypto.randomUUID()}`);
  await mkdir(staged, { recursive: true });
  try {
    if (await exists(path.join(data, "secrets.sqlite"))) await cp(path.join(data, "secrets.sqlite"), path.join(staged, "secrets.sqlite"));
    const retired = path.join(root, `.data-reset-retired-${crypto.randomUUID()}`);
    if (await exists(data)) await rename(data, retired);
    await rename(staged, data);
    await rm(retired, { recursive: true, force: true });
  } finally { await rm(staged, { recursive: true, force: true }); }
}

export async function pendingPull(root: string): Promise<Pulled | undefined> {
  const pulled = await readPulled(root);
  if (!pulled) return undefined;
  const imported = await json<{ packageId?: string }>(path.join(root, IMPORTED_MARKER)).catch(() => undefined);
  return imported?.packageId === pulled.manifest.packageId ? undefined : pulled;
}

async function assertEmptyFolder(root: string) {
  let entries: string[] = [];
  try { entries = await readdir(root); } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
  const occupied = entries.filter((name) => !name.startsWith("."));
  if (occupied.length > 0) throw Error(`Refusing to overwrite ${occupied.slice(0, 3).join(", ")}. Choose an empty directory.`);
}

type DomainView = {
  hostname: string | null; status: "none" | "pending" | "active"; url?: string; generatedUrl: string;
  record?: { type: "TXT"; name: string; value: string }; dns?: string; rules?: DomainRules;
};

export async function domainLocal(client: Pick<McpClient, "call">, deploymentId: string, request: { set?: string; clear?: boolean }): Promise<string[]> {
  if (request.clear) {
    const cleared = await client.call<{ cleared: string | null; generatedUrl: string }>("domain_clear", { projectId: deploymentId });
    return [cleared.cleared ? `${cleared.cleared} no longer serves this app. ${cleared.generatedUrl} keeps answering.` : `This app had no custom domain. It answers at ${cleared.generatedUrl}.`];
  }
  const current = await client.call<DomainView>("domain_read", { projectId: deploymentId });
  let view = current;
  if (request.set !== undefined) {
    const checked = checkHostname(request.set, current.rules ?? { suffix: "", installationHosts: [] });
    if (!checked.ok) throw Error(checked.message);
    view = await client.call<DomainView>("domain_set", { projectId: deploymentId, hostname: checked.hostname, expected: current.hostname });
  }
  if (view.status === "none") return [`This app has no custom domain. It answers at ${view.generatedUrl}.`];
  if (view.status === "active") return [`${view.url} serves this app, next to ${view.generatedUrl}. Your proxy must terminate TLS for ${view.hostname} and forward Host unchanged.`];
  return [
    `${view.hostname} does not serve yet.${view.dns ? ` ${view.dns}` : ""}`,
    `Add this record at your DNS provider: ${view.record!.type} ${view.record!.name} "${view.record!.value}"`,
    `Point ${view.hostname} at this installation's proxy, then run this command again with --set ${view.hostname}.`,
  ];
}


function positionalIn(args: readonly string[], flags: readonly string[]) {
  const prefixed = new Set(flags.map((flag) => `--${flag}`));
  return args.filter((arg, index) => !arg.startsWith("--") && !prefixed.has(args[index - 1]!));
}

function cliFlags(args: readonly string[]) {
  return {
    option(name: string, fallback?: string) {
      const i = args.indexOf(`--${name}`);
      if (i < 0) return fallback;
      const value = args[i + 1];
      if (value === undefined || value.startsWith("--")) throw Error(`--${name} needs a value.`);
      return value;
    }, positional: (flags: readonly string[]) => positionalIn(args, flags) };
}

export function toolArguments(text?: string, piped?: { key: string; value: string }): Record<string, unknown> {
  let value: unknown = {};
  if (text !== undefined) {
    try { value = JSON.parse(text); } catch { value = undefined; }
    if (!value || typeof value !== "object" || Array.isArray(value)) throw Error(`The arguments must be one JSON object, such as '{"projectId":"app_1"}', not ${text}.`);
  }
  const arguments_ = value as Record<string, unknown>;
  if (piped) arguments_[piped.key] = piped.value.replace(/[\r\n]+$/, "");
  return arguments_;
}

export async function main() {
  const argv = process.argv.slice(2);
  if (argv[0] === "--") argv.shift();
  const [command, ...args] = argv;
  if (command === "__guest-job" && args[0]) {
    const { executeGuestJob } = await import("./guest-build-job");
    await executeGuestJob(args[0]);
    return;
  }
  if (command === "build-profile") {
    const { buildProfile, loadToolchain } = await import("./guest-toolchain");
    const verify = args.includes("--verify-toolchain");
    if (verify) await loadToolchain({
      offline: process.env.KONAE_BUILD_TOOLCHAIN_OFFLINE === "1" || args.includes("--offline"), signal: AbortSignal.timeout(300_000),
    });
    console.log(JSON.stringify({ ...buildProfile, ...(verify ? { toolchainVerified: true } : {}) }));
    return;
  }
  if (!command || ["help", "--help"].includes(command)) {
    console.log(HELP);
    return;
  }
  if (SERVER_COMMANDS.includes(command)) throw Error(serverCommandMessage(command));
  if (!["login", "init", "build", "dependencies-edit", "contract", "conform", "export", "publish", "dev", "pull", "rehearse", "schema", "sql", "events", "test", "domain", "hostname", "push", "secret", "tool"].includes(command)) throw Error(`Unknown command ${command}.\n\n${HELP}`);
  const { option, positional: positionalArgs } = cliFlags(args);
  if (command === "build" && args.includes("--remote")) {
    const jsonl = args.includes("--jsonl");
    try {
      if (args.includes("--offline") || args.includes("--standard")) {
        throw Error("Use --offline and --standard with a local build.");
      }
      const root = path.resolve(option("dir", process.cwd())!);
      const { url, token } = await installationCredentials(root, option("url"));
      const { buildRemote } = await import("./managed-build-cli");
      await buildRemote({ root, installation: url, client: new McpClient(endpoint(url), { token }), jsonl });
    } catch (error) {
      const { BuildConsole } = await import("./guest-console");
      const output = new BuildConsole(jsonl);
      output.diagnostic(errorMessage(error));
      output.result({ status: "failed", cause: "admission", exitCode: 1 });
      process.exitCode = 1;
    }
    return;
  }
  if (command === "build" || command === "dependencies-edit") {
    const { buildCommand } = await import("./guest-build-cli");
    await buildCommand(command, args, option);
    return;
  }
  const root = path.resolve(option("dir", process.cwd())!);
  if (command === "schema") {
    if (args[0] !== "fingerprint") throw Error("Use schema fingerprint --dir <folder> [--data].");
    const fingerprint = await fingerprintLocal(root, args.includes("--data"));
    console.log(args.includes("--json") ? JSON.stringify({ fingerprint, source: args.includes("--data") ? "data" : "schema" }) : fingerprint);
    return;
  }
  if (command === "rehearse") {
    const settings = await readSettings(root);
    const candidate = await buildForDevelopment(root, settings);
    const result = await rehearsePulledSnapshot(root, settings, async (scratch, snapshot) => {
      const kernel = await localKernel(scratch, settings);
      return importWithLocalKernel(kernel, snapshot, option("confirm-schema"));
    }, candidate);
    console.log(JSON.stringify({ ...result, source: "current candidate against konae pull data", rehearsal: "passed" }, null, 2));
    return;
  }
  if (command === "login") {
    const url = option("url", process.env.KONAE_URL ?? "http://localhost:4173")!;
    const scopes = loginScopes(args);
    let token: string; let saved = "Saved a 24-hour MCP credential in .konae/credentials.json. Keep .konae out of Git.";
    if (args.includes("--browser")) {
      const signedIn = await browserLogin(url, scopes, { open: !args.includes("--no-open") });
      token = signedIn.token;
      saved = `Saved a ${lifetimeLabel(signedIn.expiresIn)} MCP credential with ${scopes.join(", ")} in .konae/credentials.json. Keep .konae out of Git.`;
    } else {
      const { email, password } = await loginCredentials(process.env, process.stdin);
      const verifyFrom = option("verify-from");
      token = await login(url, email, password, { code: process.env.KONAE_INVITATION_CODE, setupKey: process.env.KONAE_SETUP_KEY }, scopes, verifyFrom && path.resolve(verifyFrom));
    }
    await mkdir(path.join(root, ".konae"), { recursive: true });
    await writeFile(path.join(root, ".konae/credentials.json"), JSON.stringify({ url, token }), { mode: 0o600 });
    await chmod(path.join(root, ".konae/credentials.json"), 0o600);
    await ignoreInGit(root, [".konae/"]);
    console.log(saved);
    return;
  }
  if (command === "init") {
    const settings = await initLocal(root, { name: option("name"), template: option("template"), designSystem: option("design-system"), accent: option("accent") });
    console.log(`Created ${settings.name} in ${root}. Run it with: konae dev --dir ${root}`);
    return;
  }
  if (command === "contract") {
    const { contract, warnings, file } = await writeContract(root, path.resolve(option("out", root)!));
    for (const warning of warnings) console.warn(`Warning: ${warning.message}`);
    console.log(`Wrote the Action Contract for ${contract.actions.length} action${contract.actions.length === 1 ? "" : "s"} to ${file}, with its schema and Markdown.`);
    return;
  }
  if (command === "conform") {
    const { conformFromCli } = await import("./conform");
    process.exitCode = await conformFromCli(args);
    return;
  }
  const connection = () => installationCredentials(root, option("url"));
  const ownerClient = async () => {
    const { url, token } = await connection();
    return new McpClient(endpoint(url), { token });
  };
  if (command === "domain" || command === "hostname") {
    const deploymentId = option("deployment") ?? (args.includes("--dir") ? (await readSettings(root)).id : undefined);
    if (!deploymentId) throw Error(DOMAIN_NEEDS_DEPLOYMENT);
    const client = await ownerClient();
    const lines = command === "hostname" ? await hostnameLocal(client, deploymentId, option("set")) : await domainLocal(client, deploymentId, { set: option("set"), clear: args.includes("--clear") });
    for (const line of lines) console.log(line);
    return;
  }
  if (command === "tool") {
    const [name, text] = positionalArgs(["dir", "url", "stdin"]);
    if (!name) throw Error("Name the tool: tool <name> ['<json arguments>']. docs/mcp-tools.md lists the tools, and tool session_inspect shows what this credential may call.");
    const key = option("stdin");
    const piped = key === undefined ? undefined : { key, value: await Bun.stdin.text() };
    console.log(JSON.stringify(await (await ownerClient()).call(name, toolArguments(text, piped)), null, 2));
    return;
  }
  const config = configOf(await readSettings(root));
  if (command === "export") {
    const out = option("out");
    if (!out) throw Error("Name an empty folder for the export with --out <folder>.");
    const withData = args.includes("--with-data");
    const exported = await exportLocal(root, path.resolve(out), withData ? await connection() : undefined);
    console.log(`Exported the app folder to ${exported.output}${exported.data ? ", with the published app's data in data/" : ""}. Its secrets stay where they are set.`);
    return;
  }
  if (command === "publish") {
    const { url, token } = await connection();
    const planned = args.includes("--plan");
    const buildRef = option("build-ref");
    const reviewedArtifactDigest = option("reviewed-artifact-digest");
    let review: ManagedReleaseSelection | undefined;
    if (buildRef !== undefined || reviewedArtifactDigest !== undefined) {
      if (!buildRef?.trim() || !reviewedArtifactDigest || !/^[a-f0-9]{64}$/.test(reviewedArtifactDigest)) {
        throw Error("Pass --build-ref with the destination reference and --reviewed-artifact-digest with its SHA-256 digest.");
      }
      review = { buildRef, reviewedArtifactDigest };
    }
    if (!review) {
      const session = await new McpClient(endpoint(url), { token }).call<{ managedBuilds?: boolean }>("session_inspect", {});
      if (session.managedBuilds === true) throw Error("Review a build on this installation, then publish with --build-ref and --reviewed-artifact-digest.");
    }
    const result = await publishLocal(root, { ...config, url }, token, console.warn, confirmOnTerminal(option("confirm-schema")), planned, review);
    if (planned) {
      if (args.includes("--json")) console.log(JSON.stringify(result, null, 2));
      else {
        const value = result as Awaited<ReturnType<typeof publishLocal>>;
        console.log(`Plan for ${value.target.projectName} (${value.target.projectId}) at ${value.target.installation}`);
        console.log(`Sources ${value.sourceDigest}; artifact ${value.artifactDigest}; remote sources revision ${value.sourceRevision.planned}.`);
        console.log(value.expiresAt === null ? "This local-only baseline has no remote plan ID or expiry." : `Plan expires ${value.expiresAt}.`);
        if (value.plan.assets) {
          const { files, bytes } = value.plan.assets;
          console.log(files ? `Publishing ${files} static assets totaling ${bytes} bytes.` : "This release clears all static assets.");
        }
        if (value.plan.schema) {
          console.log(describeSchemaChange(value.plan.schema).join("\n"));
        }
        for (const requirement of value.productionRequirements) console.log(requirement);
      }
    } else console.log((result as { url: string }).url);
    return;
  }
  if (command === "secret") {
    const [action, ...rest] = args;
    const projectId = config.project.id;
    if (action === "list") {
      const listed = await (await ownerClient()).call<{ secrets: { name: string; use: string; updatedAt: number }[] }>("secrets_list", { projectId });
      if (!listed.secrets.length) console.log(`${projectId} has no secrets.`);
      for (const secret of listed.secrets) console.log(`${secret.name}  use ${secret.use}  set ${new Date(secret.updatedAt).toISOString()}`);
      return;
    }
    if (action !== "set") throw Error("Use secret set <name> or secret list.");
    const name = positionalIn(rest, ["dir", "url", "use"])[0];
    if (!name) throw Error("Name the secret: secret set <name>, then give its value on stdin.");
    const use = option("use");
    if (use && !(SECRET_USES as readonly string[]).includes(use)) throw Error(`--use takes ${SECRET_USES.join(", ")}.`);
    const value = process.stdin.isTTY ? await readSecret(`Value for ${name} (not shown): `, process.stdin, process.stderr) : pipedSecret(await Bun.stdin.text());
    if (!value) throw Error(`No value for ${name}, so nothing was set. Type it at the prompt, or pipe it in: <command that prints it> | konae secret set ${name}`);
    console.log(await setSecret(await ownerClient(), projectId, name, value, use));
    return;
  }
  const target = async (): Promise<{ deploymentId: string; feed?: string } & ({ local: LocalKernel; client?: undefined } | { client: McpClient; local?: undefined })> => {
    if (!args.includes("--prod")) {
      const settings = await readSettings(root);
      const local = await localKernel(root, settings, { build: false });
      const session = await json<{ events?: string }>(path.join(root, DEV_SESSION)).catch(() => undefined);
      return { deploymentId: settings.id, local, feed: session?.events };
    }
    const client = await ownerClient();
    const remote = await client.call<{ deployment?: { id: string } | null }>("project_inspect", { projectId: config.project.id });
    if (!remote.deployment) throw Error("This project has no Deployment yet. Publish it first.");
    return { client, deploymentId: remote.deployment.id };
  };
  if (command === "sql") {
    const file = option("file");
    const inline = positionalArgs(["dir", "url", "file"])[0];
    const sql = file ? await readFile(path.resolve(file), "utf8") : inline;
    if (!sql?.trim()) throw Error("Give the statement in quotes or with --file <file.sql>.");
    const found = await target();
    const answer = found.local ? JSON.parse(await found.local.run(["sql", sql])) : await found.client.call("database_execute", { projectId: found.deploymentId, operation: "sql", input: { sql } });
    console.log(JSON.stringify(answer, null, 2));
    return;
  }
  if (command === "test") {
    if (args.includes("--prod")) throw Error("konae test only runs against the local test Kernel.");
    const positional = positionalArgs(["dir", "file", "url", "path", "delivery-key"]);
    const [action, ...rest] = positional;
    const settings = await readSettings(root);
    const kernel = await localKernel(root, settings, { build: false });
    let result: unknown;
    if (action === "status" && rest.length === 0) result = await testControls(kernel, () => localStateSummary(root)).status();
    else if (action === "calls" && rest.length === 0) result = await testCalls(kernel);
    else if (action === "schedule" && rest.length === 1) result = await testSchedule(kernel, rest[0]);
    else if (action === "intake" && rest.length === 1) {
      const relativePath = option("path");
      const sourceFile = option("file");
      const deliveryKey = option("delivery-key");
      if (!relativePath || !sourceFile) throw Error("File intake needs --path <relative-path> and --file <completed-file>.");
      const staged = path.resolve(root, sourceFile);
      const information = await stat(staged).catch(() => undefined);
      if (!information?.isFile()) throw Error(`File intake source ${staged} is not a regular file.`);
      result = JSON.parse(await kernel.run([
        "test", "intake", rest[0], "--path", relativePath, "--file", staged,
...(deliveryKey ? ["--delivery-key", deliveryKey] : [])]));
    }
    else if (action === "reply" && rest.length === 1) {
      const file = option("file");
      const stdinFlag = args.includes("--stdin");
      if (file && stdinFlag) throw Error("Choose --stdin or --file <json>, not both.");
      if (!file && !stdinFlag) throw Error("Reply JSON must come from --stdin or --file <json>.");
      const body = file ? await readReplyFile(path.resolve(file)) : await readReplyInput(Bun.stdin.stream());
      result = await testReply(kernel, rest[0], body);
    } else if (action === "scenario" && rest.length === 1) {
      const scenario = await resolveScenarioPath(root, path.resolve(root, rest[0]));
      result = await runScenario(kernel, scenario);
    } else throw Error("Use konae test status, calls, reply <call-id> --stdin|--file <json>, schedule <action|cron:id>, intake <source> --path <relative-path> --file <completed-file>, or scenario <file>.");
    console.log(JSON.stringify(result, null, 2));
    if (action === "reply" && result && typeof result === "object" && (result as { accepted?: unknown }).accepted === false) process.exitCode = 1;
    return;
  }
  if (command === "events") {
    const { deploymentRecord, formatEvent, readEvents } = await import("./events");
    const found = await target();
    const { deploymentId, local, feed } = found;
    const record = found.local ? kernelRecord(found.local) : deploymentRecord(found.client, deploymentId);
    const days = Number(option("days", "7"));
    if (!Number.isInteger(days) || days < 1 || days > 400) throw Error("--days takes a whole number from 1 to 400.");
    const asJson = args.includes("--json");
    const seen = new Map<number, number>();
    const printed = new Set<string>();
    const read = async () => {
      const served = feed ? await (async () => {
        const feedUrl = new URL(feed);
        const token = new URLSearchParams(feedUrl.hash.slice(1)).get("control") ?? "";
        feedUrl.hash = "";
        feedUrl.pathname = "/events.json";
        feedUrl.search = new URLSearchParams({ days: String(days) }).toString();
        return fetch(feedUrl, { headers: { "X-Konae-Control": token } }).then((response) => response.ok ? response.json() as Promise<AppEvent[]> : undefined).catch(() => undefined);
      })() : undefined;
      const events = served ?? await readEvents(record, deploymentId, { days, seen, mailbox: local?.mailbox });
      for (const event of events) {
        const key = `${event.id}:${event.outcome}`;
        if (printed.has(key)) continue;
        printed.add(key);
        console.log(asJson ? JSON.stringify(event) : formatEvent(event));
      }
    };
    await read();
    if (!args.includes("--follow")) {
      if (printed.size === 0 && !asJson) console.log(`Nothing yet in the last ${days} days: no email, call, scheduled run, route or Signal.`);
      return;
    }
    for (;;) { await Bun.sleep(1000); await read().catch((error) => { console.error(errorMessage(error)); process.exit(1); }); }
  }
  if (command === "pull") {
    const { url, token } = await connection();
    const pulled = await pullLocal(root, new McpClient(endpoint(url), { token }), url, config.project.id, { dataOnly: args.includes("--data-only") });
    console.log(`${pulled.dataOnly ? "Exported data" : "Exported app/, dist/ and data"} ${describePulled(pulled)} to ${path.join(root, PULL_DIRECTORY)}. It holds the app's accounts and rows, so keep .konae out of Git.`);
    if (!pulled.dataOnly && !pulled.sourcesInstalled) console.log(`Local app/ or konae.json has edits or no recorded base, so pull kept both. Their saved copies are staged in ${path.join(root, PULL_DIRECTORY)}. Copy app/ and konae.json from there into the folder when you are ready, then run pull again to record the new source revision.`);
    console.log(`Import it into the local app with: konae dev --dir ${root} --reset`);
    return;
  }
  if (command === "push") {
    if (await pendingPull(root)) throw Error(`Exported data waits in ${path.join(root, PULL_DIRECTORY)}. Run dev --reset before push so the folder's data includes that import.`);
    const settings = await readSettings(root);
    const pushed = await pushData(root, await ownerClient(), { id: settings.id, name: settings.name, visibility: settings.visibility, signInMethods: settings.signInMethods, signupPolicy: settings.signupPolicy },
      { yes: args.includes("--yes"), confirmSchema: option("confirm-schema") });
    console.log(`Pushed. To undo it, restore backup ${pushed.backupId} with database_execute { projectId: "${pushed.deploymentId}", operation: "restore-backup", input: { backupId: "${pushed.backupId}" } }.`);
    return;
  }
  if (command === "dev") {
    const folder = await realpath(root);
    const settings = await readSettings(folder);
    if (!/^[a-z0-9_-]{1,100}$/.test(settings.id)) throw Error("The app ID uses lowercase letters, digits, underscores and hyphens.");
    const port = option("port", "8796")!;
    if (!/^\d+$/.test(port) || Number(port) < 1024 || Number(port) > 65535) throw Error("Choose a local port between 1024 and 65535.");
    const kernel = await localKernel(folder, settings, { port, confirmSchema: option("confirm-schema") });
    const pulled = await readPulled(folder);
    let reset = args.includes("--reset");
    if (!reset && await pendingPull(folder)) {
      console.log(`Exported data waits in ${path.join(folder, PULL_DIRECTORY)}. Run dev with --reset to replace data/ with it.`);
    }
    const devSession = path.join(folder, DEV_SESSION);
    let child: ReturnType<typeof Bun.spawn> | undefined;
    let feed: { url: string; stop(): void } | undefined;
    const releaseLifecycleLock = await acquireLocalLifecycleLock(folder);
    let snapshots: Awaited<ReturnType<typeof devSnapshots>> | undefined;
    let shuttingDown = false;
    let restartTask: Promise<void> | undefined;
    let queueRestart = false;
    let timer: ReturnType<typeof setTimeout>;
    let attemptedSettings = settingsDigest(settings);
    let appEdits = 0;
    let attemptedAppEdits = 0;
    let runningBuild: { snapshot: string; functionCount: number } | undefined;
    const stop = async () => { if (child && child.exitCode === null) { child.kill(); await child.exited; } };
    const launch = async (functionCount: number) => {
      const { server: started, waitForStart } = observeLocalKernel(kernel, (text) => { process.stderr.write(text); });
      child = started;
      const deadline = performance.now() + 15_000 + 180_000 * functionCount;
      const { output, listening } = await waitForStart(() => performance.now() < deadline && !shuttingDown);
      if (shuttingDown) return;
      if (!listening) {
        const message = started.exitCode === null ? "The Kernel took too long to start." : "The Kernel stopped before it served the app.";
        throw Error(`${message}\n${output.trim()}`);
      }
      const served = /Serving .+ at (\S+)/.exec(output)?.[1];
      if (!served) throw Error("The Kernel does not serve this folder. It said why above.");
      return served;
    };
    const buildForDev = async (force: boolean) => {
      const latest = await readSettings(folder);
      if (latest.id !== settings.id) throw Error("The app ID changed. Restart konae dev to open the new app.");
      const digest = settingsDigest(latest);
      const edits = appEdits;
      if (!force && digest === attemptedSettings && edits === attemptedAppEdits) return;
      attemptedSettings = digest;
      attemptedAppEdits = edits;
      const build = await buildForDevelopment(folder, latest);
      return { latest, build };
    };
    const start = async (view: Awaited<ReturnType<typeof devSnapshots>>, force = false): Promise<string | undefined> => {
      if (shuttingDown) return;
      const candidate = await buildForDev(force);
      if (!candidate || shuttingDown) return;
      const { latest, build } = candidate;
      const snapshot = await view.prepare(build.settings ?? latest, build);
      const previous = runningBuild;
      const functionCount = Object.keys(build.serverArtifact?.bundles ?? {}).length;
      let served: string | undefined;
      try {
        if (shuttingDown) return;
        await stop();
        if (shuttingDown) return;
        await view.activate(snapshot);
        if (reset) {
          reset = false;
          const resetRecord = await resetData(folder, kernel, pulled, option("confirm-schema"), { lockHeld: true });
          console.log(pulled
            ? `Replaced data/ with the data ${describePulled(pulled)}. Backup ${resetRecord.backup} holds the prior data and local queues. Reset ${resetRecord.executionId} used snapshot ${resetRecord.snapshotId} and retired ${resetRecord.callsRetired} calls and ${resetRecord.mailRetired} emails.`
            : `Emptied data/. Backup ${resetRecord.backup} holds the prior data and local queues. Reset ${resetRecord.executionId} retired ${resetRecord.callsRetired} calls and ${resetRecord.mailRetired} emails.`);
        }
        for (const line of await setDevSecrets(snapshot, kernel)) console.log(line);
        if (shuttingDown) return;
        served = await launch(functionCount);
      } catch (error) {
        if (shuttingDown) return;
        try {
          await stop();
          await view.activate(previous?.snapshot);
          if (previous && !shuttingDown) await launch(previous.functionCount);
          await view.discard(snapshot);
        } catch (recoveryError) {
          await stop();
          const detail = errorMessage(recoveryError);
          throw Error(`The development Kernel could not restore its previous build. ${detail}`, { cause: error });
        }
        throw error;
      }
      if (!served) return;
      runningBuild = { snapshot, functionCount };
      if (previous) await view.discard(previous.snapshot);
      return served;
    };
    let resolveShutdown!: () => void;
    const shutdown = new Promise<void>((resolve) => { resolveShutdown = resolve; });
    let watcher: ReturnType<typeof watch> | undefined;
    let folderWatcher: ReturnType<typeof watch> | undefined;
    let cleaned = false;
    const cleanup = async () => {
      if (cleaned) return;
      cleaned = true;
      shuttingDown = true;
      resolveShutdown();
      watcher?.close();
      folderWatcher?.close();
      clearTimeout(timer);
      try {
        await restartTask;
        await stop();
        feed?.stop();
        await rm(devSession, { force: true });
        await snapshots?.close();
      } finally {
        await releaseLifecycleLock();
      }
    };
    process.once("SIGINT", () => { shuttingDown = true; shutdownSignalCode = 130; process.exitCode = 130; resolveShutdown(); });
    process.once("SIGTERM", () => { shuttingDown = true; shutdownSignalCode = 143; process.exitCode = 143; resolveShutdown(); });
    try {
      const view = await devSnapshots(folder, settings.id);
      snapshots = view;
      const restart = () => {
        if (shuttingDown) return;
        if (restartTask) { queueRestart = true; return; }
        restartTask = (async () => {
          do {
            queueRestart = false;
            if (shuttingDown) break;
            try {
              const updated = await start(view);
              if (!shuttingDown && updated) console.log(`Updated ${updated}. Reload the app to see changes.`);
            } catch (error) {
              if (!shuttingDown) console.error(errorMessage(error));
            }
          } while (queueRestart && !shuttingDown);
        })().finally(() => { restartTask = undefined; });
        return restartTask;
      };
      let ready = false;
      const changed = () => {
        if (shuttingDown) return;
        if (!ready) { queueRestart = true; return; }
        clearTimeout(timer);
        timer = setTimeout(() => void restart(), 200);
      };
      watcher = watch(appDir(folder), { recursive: true }, (_, filename) => {
        if (filename?.split(path.sep).some(skippedName)) return;
        appEdits++;
        changed();
      });
      folderWatcher = watch(folder, (_, file) => {
        if (file === SETTINGS_FILE) changed();
      });
      const servedUrl = await start(view, true);
      if (!servedUrl || shuttingDown) return;
      console.log(servedUrl);
      const { serveEvents } = await import("./events");
      if (shuttingDown) return;
      const eventsPort = Number(option("events-port", String(Number(port) + 1)));
      try { feed = serveEvents(kernelRecord(kernel), settings.id, kernel.mailbox, eventsPort, testControls(kernel, () => localStateSummary(folder))); }
      catch { console.warn(`Port ${eventsPort} is taken, so the events page is off. Choose another with --events-port, or run events.`); }
      if (shuttingDown) return;
      if (feed) await writeFile(devSession, JSON.stringify({ events: feed.url }), { mode: 0o600 });
      if (shuttingDown) return;
      const policy = currentSignupMode(settings.signupPolicy?.mode ?? "invitation");
      if (settings.signInMethods?.includes("passkey")) {
        const envFile = path.join(folder, ".konae/kernel.env");
        await writeFile(envFile, Object.entries(kernel.env).filter(([name]) => name.startsWith("KONAE_")).map(([name, value]) => `${name}=${value}\n`).join(""), { mode: 0o600 });
        console.log("Stop dev before registering a local passkey. Run this command, restart dev, then open the link within 7 days.");
        console.log(`  env $(cat ${envFile}) ${kernel.binary} passkey enroll "Dani" --app ${settings.id}`);
      }
      if (policy !== "open" && (!settings.signInMethods || settings.signInMethods.includes("password"))) {
        const envFile = path.join(folder, ".konae/kernel.env");
        await writeFile(envFile, Object.entries(kernel.env).filter(([name]) => name.startsWith("KONAE_")).map(([name, value]) => `${name}=${value}\n`).join(""), { mode: 0o600 });
        const mailbox = kernel.mailbox;
        const test = await inviteTestAccount(kernel, mailbox).catch((error) => ({ failed: errorMessage(error) }));
        if (test.line) console.log(test.line);
        if (test.failed) console.warn(`Could not invite the test account. ${test.failed}`);
        console.log(`The Signup Policy is ${policy}. To invite another address, run this, and open the link that lands in ${mailbox}:`);
        console.log(`  env $(cat ${envFile}) ${kernel.binary} invite <email> --app ${settings.id}`);
      }
      console.log(feed
        ? `Email, calls, scheduled runs and Signals of this app: ${feed.url} in a browser, or konae events --dir ${folder} --json`
        : `See the email, calls, scheduled runs and Signals of this app with: konae events --dir ${folder} --follow`);
      ready = true;
      if (queueRestart) changed();
      await shutdown;
    } finally { await cleanup(); }
    return;
  }
}

if (import.meta.main) await main().catch(error => {
  if (shutdownSignalCode !== undefined) process.exitCode = shutdownSignalCode;
  else {
    if (error instanceof ScenarioRefusal) console.error(JSON.stringify(error.result, null, 2));
    else console.error(error.message);
    process.exitCode = 1;
  }
});
