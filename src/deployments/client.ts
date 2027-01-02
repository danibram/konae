import { currentSignupMode } from "../lib/module-state";
import type { BrowseOptions, CellEdit } from "../runtime/database-grid";
import type { FtpsDestination, FtpsTransport } from "../kernel/ftps";
import type { MiniAppProject } from "../lib/types";
import type { DatabaseAdminHost, DatabaseBackup, DatabasePage, DatabaseRunResult, DatabaseTable } from "../runtime/host";
import type { SqlValue } from "sql.js";
import type { DeploymentRecord, DeploymentVisibility } from "./manifest";
import type { BuildArtifact } from "../runtime/artifact";
import { defaultModuleStates } from "../lib/app-folder";
import { sourcesUseAuth } from "../lib/module-use";
import { McpError, platformMcp, withProjectExport, type McpClient } from "../mcp/client";
import { publishProject, type ConfirmSchema, type PublishedRelease } from "./release";

export type DeploymentReceipt = DeploymentRecord;

export function isSettingChanged(error: unknown): boolean {
  return error instanceof McpError && error.refusal?.code === "setting.changed";
}

export function isModuleChanged(error: unknown): boolean {
  return error instanceof McpError && error.refusal?.code === "module.changed";
}

export type ModuleRead = {
  projectId: string;
  modules: Record<string, {
    state: NonNullable<MiniAppProject["modules"]>[string];
    switch: boolean;
    message: string | null;
    summary: string;
    options: { key: string; type: string; values?: string[]; default?: unknown; label: string; help: string }[];
    current?: unknown;
  }>;
};

export function readModules(projectId: string) {
  return platformMcp.call<ModuleRead>("modules_read", { projectId });
}

export async function readModuleStates(projectId: string): Promise<NonNullable<MiniAppProject["modules"]>> {
  const { modules } = await readModules(projectId);
  return Object.fromEntries(Object.entries(modules).map(([name, module]) => [name, module.state]));
}

export async function setModule(projectId: string, name: string, state: Record<string, unknown>, on?: boolean, options?: Record<string, unknown>) {
  await platformMcp.call("module_set", { projectId, module: name, ...(on === undefined ? {} : { on }), ...(options ? { options } : {}), expected: state });
  return readModules(projectId);
}


export function usesAppAccounts(project: Pick<MiniAppProject, "modules" | "files">, visibility: DeploymentVisibility) {
  return visibility === "private" || project.modules?.auth?.on === true || sourcesUseAuth(Object.values(project.files));
}

export async function deployProject(project: MiniAppProject, visibility: DeploymentVisibility, artifact: BuildArtifact, confirmSchema: ConfirmSchema, initialSignupPolicy?: Pick<SignupPolicy, "mode" | "allowlist" | "passkeys">, observedSourcesRevision?: number, initialModules?: MiniAppProject["modules"], client: Pick<McpClient, "call" | "upload" | "cancel"> = platformMcp): Promise<PublishedRelease<DeploymentReceipt>> {
  const accounts = usesAppAccounts({ files: project.files, modules: initialModules ?? project.modules }, visibility);
  const policy = accounts ? initialSignupPolicy : undefined;
  const moduleStates = initialModules ? defaultModuleStates(initialModules) : undefined;
  if (moduleStates?.auth) {
    moduleStates.auth.signupPolicy = policy ?? moduleStates.auth.signupPolicy ?? { mode: "invitation", allowlist: [] };
    moduleStates.auth.on = accounts;
  }
  const methods = moduleStates?.auth?.signInMethods;
  const initialSignInMethods: SignInMethod[] | undefined = Array.isArray(methods) && methods.includes("passkey") ? methods : undefined;
  return publishProject<DeploymentReceipt>(client, {
    project,
    prepare: () => ({ sources: project, visibility, artifact, initialSignupPolicy: policy, initialSignInMethods, initialModules: moduleStates, observedSourcesRevision }),
    confirm: confirmSchema });
}

export const signupModes = ["open", "invitation", "allowlist"] as const;
export type SignupMode = (typeof signupModes)[number];
export type SignupPolicy = { projectId: string; visibility: DeploymentVisibility; mode: SignupMode; allowlist: string[]; passkeys?: boolean };

export async function readPublishedAccess(projectId: string) {
  const read = await readModules(projectId);
  const auth = read.modules.auth?.state;
  const policy = auth?.signupPolicy as { mode?: SignupMode | "closed"; allowlist?: string[]; passkeys?: boolean } | null;
  const { deployment } = await platformMcp.call<{ deployment: DeploymentReceipt | null }>("project_inspect", { projectId });
  if (!deployment) throw new Error("Publish this project before reading its Signup Policy.");
  if (!auth || (auth.on && !policy?.mode)) throw new Error("Could not read the app's account settings.");
  const methods: SignInMethod[] = (auth.signInMethods as SignInMethod[] | undefined) ?? ["password"];
  return { deployment, modules: read.modules, enabled: auth.on, methods, mode: currentSignupMode(policy?.mode), allowlist: policy?.allowlist ?? [], passkeySignup: policy?.passkeys === true };
}

export type SignInMethod = "password" | "google" | "passkey";
export type SignInMethods = {
  deploymentId: string;
  methods: SignInMethod[];
  offered: SignInMethod[];
  passkeyOrigin?: string;
  googleClient: { clientIdSet: boolean; clientSecretSet: boolean };
  redirectUris: string[];
  notice?: string;
};

export async function enableAccountMethod(projectId: string, method: "password" | "passkey") {
  const { modules } = await readModules(projectId);
  const state = modules.auth.state;
  const methods = Array.isArray(state.signInMethods) ? state.signInMethods : ["password"];
  if (methods.includes(method)) return;
  const signInMethods = method === "password" ? ["password", ...methods] : [...methods, "passkey"];
  const saved = await setModule(projectId, "auth", state, true, { signInMethods });
  if (JSON.stringify(saved.modules.auth.state.signInMethods) !== JSON.stringify(signInMethods)) {
    throw Error("Could not confirm the sign-in methods. Refresh the accounts list.");
  }
}

export const GOOGLE_CLIENT_ID = "google_client_id";
export const GOOGLE_CLIENT_SECRET = "google_client_secret";

export function setGoogleClientPart(projectId: string, name: typeof GOOGLE_CLIENT_ID | typeof GOOGLE_CLIENT_SECRET, value: string) {
  return platformMcp.call<{ projectId: string; name: string; updatedAt: number }>("secret_set", { projectId, name, value, use: "google" });
}

export type AppUserState = "pending" | "active" | "suspended";
export type AppUser = {
  userId: string;
  email: string | null;
  name: string;
  enrollmentId: string | null;
  enrollmentExpiresAt: number | null;
  passkeys: { id: string; rp: string; createdAt: number }[];
  displayName?: string;
  credentials?: { id: string; rp: string; created: number; used: number | null; revoked: number | null }[];
  state: AppUserState;
  verified: boolean;
  emailVerified?: boolean;
  ownerVerifiedAt?: number | null;
  needsPassword?: boolean;
  canEnrollPasskey?: boolean;
  canAddPasskey?: boolean;
  canResetPasskeys?: boolean;
  setupId?: string | null;
  verificationId?: string | null;
  pendingInvitationId?: string | null;
  verifiedAt: number | null;
  createdAt: number;
};

export type PasskeyLink = { user: AppUser; url: string; enrollmentId: string; expiresAt: number };

export async function managePasskey(
  projectId: string,
  action: "enroll" | "add" | "restart" | "reset" | "revoke" | "cancel",
  target: string,
  options: { email?: string; key?: string; confirm?: string; password?: string } = {},
): Promise<PasskeyLink | undefined> {
  const response = await fetch("/_konae/owner/passkeys", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ projectId, action, target, ...options }),
  });
  const result: unknown = await response.json();
  if (!result || typeof result !== "object") throw Error("Could not read the passkey response.");
  if (!response.ok) throw Error("error" in result ? String(result.error) : "Could not manage this account.");
  if (!("userId" in result) || typeof result.userId !== "string") throw Error("Missing account ID.");
  const userId = action === "enroll" ? result.userId : target;
  const { users } = await listAppUsers(projectId, { userId });
  const user = users.find(row => row.userId === userId);
  if (user && result.userId === userId) {
    if (action === "revoke" && user.credentials?.some(key => key.id === options.key && key.revoked)) return;
    if (action === "cancel" && !user.enrollmentId) return;
    if (action !== "revoke" && action !== "cancel"
      && (action !== "enroll" || user.email === (options.email ?? null))
      && user.state === (action === "add" ? "active" : "pending")
      && "enrollmentId" in result && user.enrollmentId && user.enrollmentId === result.enrollmentId
      && "url" in result && typeof result.url === "string"
      && "expiresAt" in result && typeof result.expiresAt === "number") {
      return { user, enrollmentId: user.enrollmentId, url: result.url, expiresAt: result.expiresAt };
    }
  }
  throw Error("Could not confirm the change. Refresh the accounts list.");
}

export type AppUserPage = { users: AppUser[]; nextCursor: string | null };

export function listAppUsers(deploymentId: string, options: { limit?: number; cursor?: string; state?: AppUserState; userId?: string } = {}) {
  return platformMcp.call<AppUserPage>("app_users_list", { projectId: deploymentId, ...options });
}

export async function verifyAppUser(projectId: string, userId: string, email: string, replaceSetupLink = false) {
  const result = await platformMcp.call<{ setupId?: string; setupUrl?: string; expiresAt?: number }>(
    "app_user_verify", { projectId, userId, email, ...(replaceSetupLink ? { replaceSetupLink } : {}) },
  );
  const { users } = await listAppUsers(projectId, { userId });
  const account = users.find((user) => user.userId === userId && user.email === email);
  if (!account?.verified || !account.ownerVerifiedAt || account.state !== "active") {
    throw new Error("Could not confirm owner verification. Refresh the account before trying again.");
  }
  if (!account.needsPassword) return;
  if (!result.setupUrl || !result.expiresAt || !result.setupId || account.setupId !== result.setupId) {
    throw new Error("The account is active. Refresh the list and replace the password link before sharing it.");
  }
  return { url: result.setupUrl, expiresAt: result.expiresAt, setupId: result.setupId };
}

export async function sendAppUserVerification(projectId: string, userId: string, email: string) {
  const link = await platformMcp.call<{
    verificationId: string; purpose: "verification" | "recovery"; expiresAt: number;
    delivery: "queued" | "local-mailbox"; url?: string;
  }>("app_user_send_verification", { projectId, userId, email });
  const result = await listAppUsers(projectId, { userId });
  const account = result.users.find((user) => user.userId === userId && user.email === email);
  if (account?.emailVerified ?? account?.verified) return { verified: true as const };
  if (!link.verificationId || account?.verificationId !== link.verificationId) {
    throw new Error("Could not confirm the new link. Refresh the account before trying again.");
  }
  return { verified: false as const, ...link };
}

export function suspendAppUser(deploymentId: string, userId: string) {
  return platformMcp.call<{ userId: string; email: string; state: AppUserState }>("app_user_suspend", { projectId: deploymentId, userId });
}

export function resumeAppUser(deploymentId: string, userId: string) {
  return platformMcp.call<{ userId: string; email: string; state: AppUserState }>("app_user_resume", { projectId: deploymentId, userId });
}


export function enterAsAppUser(deploymentId: string, userId: string) {
  return platformMcp.call<{ userId: string; email: string; url: string; expiresAt: number }>("app_user_enter", { projectId: deploymentId, userId });
}

export type InvitationStatus = "pending" | "expired" | "needs-resend" | "already-member" | "accepted" | "revoked";

export type InvitationDelivery = "queued" | "failed" | "not-sent";
export type AppInvitation = {
  invitationId: string; email: string; status: InvitationStatus; invitedBy: string;
  createdAt: number; expiresAt: number; acceptedAt: number | null; revokedAt: number | null;
  delivery: InvitationDelivery; sends: number;
};

export type InvitationResult =
  | { email: string; status: "invited"; invitationId: string; expiresAt: number; acceptable: boolean; delivery: InvitationDelivery | "local-mailbox"; acceptUrl?: string }
  | { email: string; status: "already-invited"; invitationId: string; acceptable: boolean }
  | { email: string; status: "already-member" | "suspended" | "invalid-email" };

export function createAppInvitations(deploymentId: string, emails: string[], idempotencyKey: string, displayName?: string) {
  return platformMcp.call<{ deploymentId: string; policy: SignupMode; results: InvitationResult[] }>("app_invitations_create", { projectId: deploymentId, emails, idempotencyKey, ...(displayName ? { displayName } : {}) });
}

export function listAppInvitations(deploymentId: string, options: { limit?: number; cursor?: string } = {}) {
  return platformMcp.call<{ invitations: AppInvitation[]; nextCursor: string | null }>("app_invitations_list", { projectId: deploymentId, ...options });
}

export function resendAppInvitation(deploymentId: string, invitationId: string, idempotencyKey: string) {
  return platformMcp.call<{ invitationId: string; email: string; status: "invited"; expiresAt: number; delivery: InvitationDelivery | "local-mailbox"; acceptUrl?: string }>("app_invitation_resend", { projectId: deploymentId, invitationId, idempotencyKey });
}

export function revokeAppInvitation(deploymentId: string, invitationId: string) {
  return platformMcp.call<{ invitationId: string; email: string; status: "revoked" }>("app_invitation_revoke", { projectId: deploymentId, invitationId });
}


export type MailStatus = {
  transport: string | null;
  sending: boolean;
  reason?: string;
  from?: string;
  preflight?: { state: "checking" | "ready" | "refused"; reason?: string | null; checkedAt?: number | null };
  queue?: Record<string, unknown>;
};

export function readMailStatus(refresh = false) {
  return platformMcp.call<MailStatus>("mail_status", refresh ? { refresh: true } : {});
}

export type ProjectSecret = { name: string; updatedAt: number; use: "route" | "call"; svixKey: boolean };


export async function listSecrets(projectId: string) {
  const answer = await platformMcp.call<{ projectId: string; secrets: Array<Omit<ProjectSecret, "use"> & { use: ProjectSecret["use"] | "google" }> }>("secrets_list", { projectId });
  return { ...answer, secrets: answer.secrets.filter((secret): secret is ProjectSecret => secret.use !== "google") };
}

export function setSecret(projectId: string, name: string, value: string, use: "route" | "call" = "route") {
  return platformMcp.call<{ projectId: string; name: string; updatedAt: number }>("secret_set", { projectId, name, value, ...(use === "call" ? { use } : {}) });
}

export function deleteSecret(projectId: string, name: string) {
  return platformMcp.call<{ projectId: string; name: string; deleted: boolean }>("secret_delete", { projectId, name });
}

export type FileVisibility = "public" | "private";

export type ApiKey = { keyId: string; name: string; actions: string[]; files: FileVisibility[]; createdAt: number; revokedAt: number | null; revokedReason?: "import" | null };

export function listApiKeys(deploymentId: string) {
  return platformMcp.call<{ deploymentId: string; keys: ApiKey[] }>("api_keys_list", { projectId: deploymentId });
}


export function createApiKey(deploymentId: string, name: string, actions: string[], files: FileVisibility[]) {
  return platformMcp.call<ApiKey & { key: string }>("api_keys_create", { projectId: deploymentId, name, actions, files });
}

export function revokeApiKey(deploymentId: string, keyId: string) {
  return platformMcp.call<{ keyId: string; revoked: boolean }>("api_keys_revoke", { projectId: deploymentId, keyId });
}


export type { FtpsDestination } from "../kernel/ftps";
export type FtpsCredential = {
  credentialId: string;
  destination: string;
  label: string;
  createdAt?: number;
  expiresAt?: number | null;
  revokedAt?: number | null;
};
export type FtpsCredentialList = { destinations: Record<string, FtpsDestination>; credentials: FtpsCredential[] };
export type FtpsConnection = {
  destination: string;
  transport: FtpsTransport;
  tlsAvailable: boolean;
  plainFtpAvailable: boolean;
  available: boolean;
  credentialId: string;
  host: string;
  port: number;
  username: string;
  password: string;
  expiresAt?: number;
  uploadId?: string;
};

export function listFtpsCredentials(projectId: string) {
  return platformMcp.call<FtpsCredentialList>("ftps_credentials_list", { projectId });
}

export async function ftpsWriteThenReadBack<T>(write: () => Promise<T>, onWritten: (value: T) => void, readBack: () => Promise<FtpsCredentialList>) {
  const written = await write();
  onWritten(written);
  return readBack();
}

export function createFtpsDevice(projectId: string, destination: string, label: string) {
  return platformMcp.call<FtpsConnection>("ftps_device_create", { projectId, destination, label });
}

export function rotateFtpsDevice(projectId: string, credentialId: string) {
  return platformMcp.call<FtpsConnection>("ftps_device_rotate", { projectId, credentialId });
}

export function revokeFtpsCredential(projectId: string, credentialId: string) {
  return platformMcp.call<{ credentialId: string; revoked: boolean }>("ftps_credential_revoke", { projectId, credentialId });
}

export class HostedDatabaseClient implements DatabaseAdminHost {
  constructor(readonly deploymentId: string) {}

  inspectDatabase() {
    return this.request<DatabaseTable[]>({ operation: "inspect" });
  }

  runSql(sql: string) {
    return this.request<DatabaseRunResult>({ operation: "sql", sql });
  }

  browseTable(tableName: string, options: BrowseOptions = {}) {
    return this.request<DatabasePage>({ operation: "browse", tableName, ...options });
  }

  updateCells(tableName: string, edits: CellEdit[]) {
    return this.request({ operation: "update-cell", tableName, edits });
  }

  updateCell(tableName: string, rowId: SqlValue, columnName: string, value: SqlValue) {
    return this.request({ operation: "update-cell", tableName, rowId, columnName, value });
  }

  insertRow(tableName: string, values: Record<string, SqlValue>) {
    return this.request({ operation: "insert-row", tableName, values });
  }

  deleteRow(tableName: string, rowId: SqlValue) {
    return this.request({ operation: "delete-row", tableName, rowId });
  }

  listDatabaseBackups() {
    return this.request<DatabaseBackup[]>({ operation: "list-backups" });
  }

  createDatabaseBackup(label = "Manual backup") {
    return this.request<DatabaseBackup>({ operation: "create-backup", label });
  }

  restoreDatabaseBackup(backupId: string) {
    return this.request<DatabaseBackup>({ operation: "restore-backup", backupId });
  }


  exportDatabase() {
    return withProjectExport(platformMcp, this.deploymentId, ({ downloads }) => platformMcp.download(downloads.database));
  }

  private async request<T = unknown>(payload: Record<string, unknown>): Promise<T> {
    const { operation, ...input } = payload;
    return platformMcp.call<T>("database_execute", { projectId: this.deploymentId, operation, input });
  }
}


export type MaintenanceState = { maintenance: boolean; since: number | null; unreadable: boolean; installation: string | null };

export function readMaintenance(deploymentId: string) {
  return platformMcp.call<MaintenanceState>("maintenance_read", { projectId: deploymentId });
}


export function setMaintenance(deploymentId: string, on: boolean, expected: boolean) {
  return platformMcp.call<MaintenanceState>("maintenance_set", { projectId: deploymentId, on, expected });
}


export type PublishedFile = {
  id: string; name: string; size: number; contentType: string | null; createdAt: number;
  uploadedBy: string | null; uploadedByEmail: string | null;
  visibility: "public" | "private" | "app-users" | "destination"; destination?: string;
};
export type PublishedFiles = { files: PublishedFile[]; nextCursor: string | null; total: number; totalBytes: number };
export const listPublishedFiles = (deploymentId: string, cursor?: string) =>
  platformMcp.call<PublishedFiles>("project_files_list", { projectId: deploymentId, ...(cursor ? { cursor } : {}) });

export type ContactEmailState = { deploymentId: string; contactEmail: string | null; ownerNotices: string[] };

export function readContactEmail(deploymentId: string) {
  return platformMcp.call<ContactEmailState>("contact_email_read", { projectId: deploymentId });
}


export function setContactEmail(deploymentId: string, email: string | null, expected: string | null) {
  return platformMcp.call<ContactEmailState>("contact_email_set", { projectId: deploymentId, email, expected });
}
