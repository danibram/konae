import { currentSignupMode } from "../lib/module-state";
import type { ApiKey, AppInvitation, AppUser, AppUserState, InvitationDelivery, InvitationResult, MailStatus, ModuleRead, SignInMethod, SignInMethods, SignupMode, SignupPolicy } from "../deployments/client";
import { usesAppAccounts } from "../deployments/client";
import type { CandidateProject } from "../deployments/source-digest-identity";
import type { DeploymentVisibility } from "../deployments/manifest";
import { actionsForDisplay } from "../kernel/actions";
import { bodyFromFields } from "../kernel/route-declaration";
import { ownerFixes } from "../kernel/refusal";
import { McpError } from "../mcp/client";
import { settingsPath } from "./settings-sections";


export type Tone = "neutral" | "accent" | "success" | "warning" | "danger";

export const signupModeCopy: Record<SignupMode, { label: string; sentence: string; advanced?: true }> = {
  open: { label: "Open", sentence: "Anyone who opens the published app can create an app account." },
  invitation: { label: "Invitation only", sentence: "Only people you invite can create an app account with a one-time link that expires after seven days." },
  allowlist: { label: "Allowlist", sentence: "Only the emails and @domains you list can create an app account, and listing an address sends no invitation.", advanced: true },
};

export const firstPublishModes: SignupMode[] = ["invitation", "open"];

export type InitialAccess = {
  signupPolicy: Pick<SignupPolicy, "mode" | "allowlist" | "passkeys">;
  signInMethods: SignInMethod[];
};

export type AccountChoice = "email" | "optional" | "personal";

export function firstPublishAccess(project: CandidateProject, visibility: DeploymentVisibility, options: { mode?: SignupMode; choice?: AccountChoice } = {}): InitialAccess | undefined {
  const { mode, choice } = options;
  const settings = project.initialSettings;
  const modules = { ...project.modules, ...settings?.modules };
  const auth = modules.auth;
  const policy = settings?.signupPolicy ?? (auth?.signupPolicy as InitialAccess["signupPolicy"] | undefined);
  const methods: SignInMethod[] = settings?.signInMethods ?? (auth?.signInMethods as SignInMethod[] | undefined) ?? ["password"];
  if (!settings?.signupPolicy && !usesAppAccounts({ files: project.files, modules }, visibility)) return;
  if (choice === "personal") {
    if (visibility !== "private") throw new Error("Passkeys alone require a private app.");
    return { signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["passkey"] };
  }
  const signupMode = mode ?? currentSignupMode(policy?.mode) ?? "invitation";
  const signInMethods: SignInMethod[] = choice === undefined ? methods : ["password"];
  if (choice && methods.includes("google")) signInMethods.push("google");
  if (choice === "optional") signInMethods.push("passkey");
  return {
    signupPolicy: {
      mode: signupMode, allowlist: signupMode === "allowlist" ? policy?.allowlist ?? [] : [],
      ...(signupMode === "open" && policy?.passkeys && signInMethods.includes("passkey") ? { passkeys: true } : {}),
    },
    signInMethods,
  };
}

export function accountChoice(methods: SignInMethod[]): AccountChoice {
  return methods.includes("passkey") ? methods.includes("password") ? "optional" : "personal" : "email";
}

type PasskeyAccount = Pick<AppUser, "state" | "email" | "verified" | "canEnrollPasskey" | "canAddPasskey" | "canResetPasskeys" | "needsPassword" | "credentials">;

export function canResetPasskeys(user: PasskeyAccount, passkeysOnly: boolean) {
  return user.state !== "suspended" && (user.canResetPasskeys ?? (user.email === null || (passkeysOnly && user.verified)));
}

export function passkeyAction(user: PasskeyAccount & Pick<AppUser, "passkeys">, passkeysOnly: boolean) {
  if (user.state === "suspended") return;
  if (user.canEnrollPasskey ?? (!user.email && user.state === "pending" && !user.credentials?.length)) return "restart";
  if (user.state === "active" && (user.canAddPasskey ?? (user.passkeys.length > 0 || (!user.needsPassword && !canResetPasskeys(user, passkeysOnly))))) return "add";
}

export function methodLabel(methods: SignInMethod[]) {
  if (accountChoice(methods) === "personal") return "Passkeys only";
  return ["Password", ...(methods.includes("google") ? ["Google"] : []), ...(methods.includes("passkey") ? ["optional passkeys"] : [])].join(", ");
}

export function signInFacts(auth: ModuleRead["modules"][string] | undefined) {
  const methods = (auth?.state.signInMethods as SignInMethod[] | undefined) ?? ["password"];
  const current = auth?.current as Partial<Pick<SignInMethods, "passkeyOrigin" | "googleClient" | "redirectUris" | "notice">> | undefined;
  const saved = auth?.state.signupPolicy as InitialAccess["signupPolicy"] | null | undefined;
  const policy = saved && { ...saved, mode: currentSignupMode(saved.mode) };
  return {
    methods, policy, personal: accountChoice(methods) === "personal", passkeyOrigin: current?.passkeyOrigin,
    googleClient: current?.googleClient ?? { clientIdSet: false, clientSecretSet: false }, redirectUris: current?.redirectUris ?? [], notice: current?.notice };
}

export function accessEffect(visibility: DeploymentVisibility, { mode, passkeys }: Pick<SignupPolicy, "mode" | "passkeys">, personal: boolean) {
  if (personal && mode === "open" && passkeys) return `Anyone can create an account with a name and a passkey${visibility === "private" ? ", and then open this private app" : ""}. No email or password is required.`;
  if (personal && visibility === "public") return "Anyone can open the page. Only people you enroll get an account, with a passkey on their device. No email or password is required.";
  if (personal) return "Only people you invite can enter. Each person confirms a passkey on their device. No password is required.";
  if (visibility === "private" && mode === "open") return "Anyone can create an app account and then open this private app.";
  if (visibility === "public" && mode === "invitation") return "Anyone can open the page. Only people you invite can create an app account.";
  return signupModeCopy[mode].sentence;
}

export const visibilityCopy: Record<DeploymentVisibility, { label: string; sentence: string }> = {
  public: { label: "Public", sentence: "Anyone with the link can open the app and run actions marked Anyone without an app account." },
  private: { label: "Private", sentence: "A person needs an active app account before the app loads." } };

export function republishAccessNote(current: { visibility: DeploymentVisibility; mode?: SignupMode }, next: DeploymentVisibility): string {
  if (current.visibility === "public" && next === "private" && current.mode === "open") {
    return `This publish makes the app private, so Open signup becomes Invitation only. Invite people or change the policy in ${settingsPath("users")} afterwards.`;
  }
  if (current.visibility === "public" && next === "private") {
    return `This publish makes the app private. Signup stays the same. Change it in ${settingsPath("users")}.`;
  }
  return `Publishing again keeps the current signup rules. Change them in ${settingsPath("users")}. Who can open the app is set in ${settingsPath("rules")}.`;
}

export const MAX_INVITATION_BATCH = 50;

export function parseEmailBatch(text: string): { emails: string[]; tooMany: boolean } {
  const seen = new Set<string>();
  for (const entry of text.split(/[\s,;]+/)) {
    const email = entry.trim().toLowerCase();
    if (email) seen.add(email);
  }
  const emails = [...seen];
  return { emails, tooMany: emails.length > MAX_INVITATION_BATCH };
}

export type PendingBatch = { emails: string; key: string };

export function batchKey(previous: PendingBatch | null, emails: string[], newKey: () => string = () => `invite-${crypto.randomUUID()}`): PendingBatch {
  const signature = [...emails].sort().join("\n");
  if (previous && previous.emails === signature) return previous;
  return { emails: signature, key: newKey() };
}

export const userStateView: Record<AppUserState, { label: string; tone: Tone; sentence: string }> = {
  active: { label: "Active", tone: "success", sentence: "This person can sign in once they finish setup." },
  pending: { label: "Pending", tone: "warning", sentence: "This person needs to finish setting up access." },
  suspended: { label: "Suspended", tone: "danger", sentence: "Cannot sign in. The app account and its rows stay." },
};

const statusView: Record<AppInvitation["status"], { label: string; tone: Tone }> = {
  pending: { label: "Pending", tone: "accent" },
  expired: { label: "Expired", tone: "warning" },
  "needs-resend": { label: "Needs resend", tone: "warning" },
  "already-member": { label: "Has an app account", tone: "success" },
  accepted: { label: "Accepted", tone: "success" }, revoked: { label: "Revoked", tone: "neutral" } };

export const deliveryView: Record<InvitationDelivery, { label: string; tone: Tone }> = {
  queued: { label: "Handed to mail", tone: "neutral" },
  failed: { label: "Sending failed", tone: "danger" }, "not-sent": { label: "No email sent", tone: "warning" } };

export function invitationView(invitation: Pick<AppInvitation, "status" | "delivery" | "sends">) {
  const status = statusView[invitation.status];
  const open = invitation.status === "pending" || invitation.status === "expired" || invitation.status === "needs-resend";
  const delivery = invitation.status === "needs-resend"
    ? { label: "Link no longer works", tone: "warning" as Tone }
    : deliveryView[invitation.delivery];
  return {
    ...status,
    delivery,
    sends: invitation.sends === 1 ? "Sent once" : `Sent ${invitation.sends} times`,
    canResend: open, canRevoke: open };
}

export function invitationResultMessage(result: InvitationResult): { label: string; text: string; tone: Tone } {
  switch (result.status) {
    case "invited": {
      const sent = result.delivery === "queued" ? "Invitation email handed to mail."
        : result.delivery === "local-mailbox" ? `No email left the server; this installation writes mail to its mailbox file. Send this link to the person yourself.`
        : result.delivery === "failed" ? "The invitation exists but its email failed. Resend it." : "The invitation exists but no email left. Resend it.";
      const ok = (result.delivery === "queued" || result.delivery === "local-mailbox") && result.acceptable;
      return { label: ok ? "Invited" : "Check", text: result.acceptable ? sent : `${sent} The allowlist does not include this address; add it or choose Invitation only.`, tone: ok ? "success" : "warning" };
    }
    case "already-invited":
      return { label: "Already invited", text: "Resend from the list to send a new link.", tone: "neutral" };
    case "already-member":
      return { label: "Has an app account", text: "Already has an active app account.", tone: "neutral" };
    case "suspended":
      return { label: "Suspended", text: "This app account is suspended. Resume it instead.", tone: "warning" };
    case "invalid-email":
      return { label: "Not valid", text: "Not a valid email address.", tone: "danger" };
  }
}

export function selfInviteOutcome(result: InvitationResult | undefined, listed: Pick<AppInvitation, "delivery"> | undefined, email: string): { sent: boolean; text: string; link?: string } {
  if (!result) return { sent: false, text: `The invitation call answered nothing. Open ${settingsPath("users")} and check it there.` };
  if (result.status !== "invited" && result.status !== "already-invited") return { sent: false, text: invitationResultMessage(result).text };
  if (!result.acceptable) return { sent: false, text: `The invitation to ${email} exists, but this app's Signup Policy does not accept that address, so its link will not open the app. In ${settingsPath("users")}, add ${email} to the allowlist or choose Invitation only.` };
  if (!listed) return { sent: false, text: `The invitation does not show in ${settingsPath("users")} yet. Open it and check there.` };
  if (result.status === "already-invited") return { sent: true, text: `An invitation to ${email} is already waiting. Open the link in that email, or resend it from ${settingsPath("users")} if it is lost.` };
  if (result.delivery === "local-mailbox") return { sent: true, text: result.acceptUrl ? "No email left this server. Open the invitation to finish signing in." : `No email left this server. Resend the invitation from ${settingsPath("users")} to get its link.`, link: result.acceptUrl };
  if (result.delivery === "queued") return { sent: true, text: `Invitation sent to ${email}. Open the link in that email to set up your account and enter the app.` };
  return { sent: false, text: `The invitation to ${email} exists, but its email did not leave. Resend it from ${settingsPath("users")}.` };
}

export function mailReadiness(status: MailStatus | null): { ready: boolean; reason: string } {
  if (!status) return { ready: false, reason: "Checking whether this installation can send email." };
  if (status.sending) return { ready: true, reason: "" };
  if (!status.transport) return { ready: false, reason: "This installation has no mail transport, so it cannot send invitations. The operator sets KONAE_MAIL_TRANSPORT." };
  if (status.preflight?.state === "checking") return { ready: false, reason: "This installation is still checking its mail sender. Invitations wait until it passes." };
  const why = status.preflight?.reason ? ` ${status.preflight.reason.replace(/\.?$/, ".")}` : "";
  return { ready: false, reason: `This installation cannot send email: the provider refused the sender.${why}` };
}

export function formatDate(seconds: number, locale?: string) {
  return new Date(seconds * 1000).toLocaleDateString(locale, { year: "numeric", month: "short", day: "numeric" });
}

export function expiryText(invitation: Pick<AppInvitation, "status" | "expiresAt" | "acceptedAt" | "revokedAt">, nowSeconds = Date.now() / 1000, locale?: string) {
  if (invitation.status === "accepted" && invitation.acceptedAt) return `Accepted ${formatDate(invitation.acceptedAt, locale)}`;
  if (invitation.status === "revoked" && invitation.revokedAt) return `Revoked ${formatDate(invitation.revokedAt, locale)}`;
  if (invitation.status === "already-member" || invitation.status === "needs-resend") return "";
  if (invitation.expiresAt <= nowSeconds) return `Expired ${formatDate(invitation.expiresAt, locale)}`;
  return `Expires ${formatDate(invitation.expiresAt, locale)}`;
}


export type RouteAction = { name: string; method: "GET" | "POST"; path: string; signature?: { header: string; secret: string }; fields?: Record<string, string>; inputs: Array<{ key: string; type: string }> };

export function routeActions(source: string | undefined): RouteAction[] {
  return actionsForDisplay(source).flatMap((action) => action.http ? [{
    name: action.name,
    method: action.http.method,
    path: action.http.path,
    ...(action.http.signature ? { signature: action.http.signature } : {}),
    ...(action.http.fields ? { fields: action.http.fields } : {}),
    inputs: action.bindings.flatMap((binding) => binding.source === "input" ? [{ key: binding.key, type: binding.type }] : []),
  }] : []).sort((a, b) => a.name.localeCompare(b.name));
}

export function secretUsage(source: string | undefined): Map<string, string[]> {
  const usage = new Map<string, string[]>();
  for (const action of routeActions(source)) {
    if (!action.signature) continue;
    usage.set(action.signature.secret, [...(usage.get(action.signature.secret) ?? []), action.name]);
  }
  return usage;
}

export const SECRET_NAME = /^[a-z][a-z0-9_]{0,63}$/;

export type FirstAccessChoice = { visibility: DeploymentVisibility; mode?: SignupMode; choice?: AccountChoice };

export function secretNameProblem(name: string): string {
  return SECRET_NAME.test(name) ? "" : "A secret name uses lowercase letters, digits and \"_\", starting with a letter, up to 64 characters.";
}

export function googleClientIdProblem(value: string): string {
  if (value.startsWith("GOCSPX-")) return "This looks like the client secret. The client ID ends with .apps.googleusercontent.com.";
  return /^[\w-]+\.apps\.googleusercontent\.com$/.test(value) ? "" : "The client ID ends with .apps.googleusercontent.com. Copy it whole from the Google console.";
}

export function secretValueProblem(value: string): string {
  return value.length < 16 || value.length > 512 || !/^[\x21-\x7e]+$/.test(value) ? "A secret value is 16 to 512 printable ASCII characters without spaces." : "";
}

export function secretProblem(name: string, value: string): string {
  return secretNameProblem(name) || secretValueProblem(value);
}

export function redirectUriLabel(uri: string, index: number): string {
  if (index === 0) return "Redirect URI";
  return new URL(uri).pathname.startsWith("/p/") ? "Redirect URI for the path address" : "Redirect URI for your custom domain";
}

export type GoogleField = "clientId" | "clientSecret";

export function googleRefusal(cause: unknown, saving?: GoogleField): { message: string; field?: GoogleField } | null {
  const refusal = cause instanceof McpError ? cause.refusal : undefined;
  if (!refusal || !ownerFixes(refusal.code)) return null;
  return { message: refusal.message, field: refusal.code.startsWith("secret.") ? saving : undefined };
}

const KEY_PLACEHOLDER = "$KONAE_API_KEY";

function sample(type: string) {
  return type === "number" ? 1 : type === "boolean" ? true : "text";
}

function shellQuote(value: string) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

export function routeCurl(appUrl: string, action: RouteAction, key = KEY_PLACEHOLDER): string {
  const auth = `-H "Authorization: Bearer ${key}"`;
  const base = appUrl.replace(/\/$/, "");
  if (action.method === "GET") {
    const query = new URLSearchParams(action.inputs.map((input) => [input.key, String(sample(input.type))])).toString();
    return `curl ${auth} "${base}${action.path}${query ? `?${query}` : ""}"`;
  }
  const body = JSON.stringify(bodyFromFields(action.fields, Object.fromEntries(action.inputs.map((input) => [input.key, sample(input.type)]))));
  return `curl -X POST ${auth} -H 'Content-Type: application/json' --data ${shellQuote(body)} "${base}${action.path}"`;
}

export function fileCurl(appUrl: string, key = KEY_PLACEHOLDER): string {
  return `curl -OJ -H "Authorization: Bearer ${key}" "${appUrl.replace(/\/$/, "")}/_konae/files/<file id>"`;
}

export function revokedKeyNotes(keys: Pick<ApiKey, "name" | "actions" | "files" | "revokedAt" | "revokedReason">[]): string[] {
  const revoked = keys.filter((key) => key.revokedAt);
  const imported = revoked.filter((key) => key.revokedReason === "import");
  const byOwner = revoked.filter((key) => key.revokedReason !== "import");
  const notes: string[] = [];
  if (byOwner.length) notes.push(`${byOwner.length === 1 ? "1 revoked key" : `${byOwner.length} revoked keys`}: ${byOwner.map((key) => key.name).join(", ")}.`);
  if (imported.length) {
    const scope = (key: (typeof imported)[number]) => [...key.actions, ...key.files.map((visibility) => `${visibility} files`)].join(", ");
    notes.push(`Revoked at import, because keys do not work on another machine: ${imported.map((key) => `${key.name} (${scope(key)})`).join("; ")}. Create a new key for each program that still needs access.`);
  }
  return notes;
}

export function apiKeyProblem(name: string, actions: string[], files: string[]): string {
  if (!name.trim()) return "Name the key so you can tell it apart later.";
  if (name.trim().length > 80) return "A key name is 1 to 80 characters.";
  if (actions.length === 0 && files.length === 0) return "Choose at least one route or file visibility for the key.";
  return "";
}
