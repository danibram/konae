import { assetDataUrl } from "./asset-data-url";
import type { MiniAppProject } from "../lib/types";
import { sourceBytes } from "../lib/source-files";
import { resolveReference, servedPath } from "../lib/static-artifact.js";
import { sdkRequired } from "../lib/module-use";
import { renderCapsuleDocument } from "./artifact";
import { previewToolNames } from "../mcp/preview";

const previewSdk = String.raw`
  const methods = ${JSON.stringify(previewToolNames)};
  function request(method, payload) {
    return callTool(methods[method], payload || {});
  }
  window.miniapp = {
    functions: {
      call: async () => { throw Error('The editor preview does not run Functions. Use konae dev or a Deployment.'); }
    },
    page: {
      get params() { return {}; },
      url: (path) => {
        if (typeof path !== 'string' || !path.startsWith('/') || path.startsWith('//')) throw Error('An app page path must start with one slash.');
        return path;
      },
    },
    actions: {
      call: (name, input = {}) => request('actions.invoke', { name, input })
    },
    auth: {
      session: () => request('auth.session'),
      options: async () => ({ password: true, google: false, passkey: false, signup: 'open', emailSignup: true, passkeySignup: false, verifiesEmail: false }),
      signIn: () => request('auth.signIn'),
      signInWithPassword: () => request('auth.signIn'),
      signInWithPasskey: () => request('auth.managePasskeys'),
      signUp: async () => ({ status: 'signed-in', session: await request('auth.signIn') }),
      signUpWithPasskey: () => request('auth.managePasskeys'),
      requestPasswordReset: async () => ({ status: 'link-sent', message: 'The editor preview sends no email.' }),
      readLink: async () => null,
      completeLink: async () => { throw Error('The editor preview has no email links. Use the published app.'); },
      continueToApp: async () => {},
      managePasskeys: () => request('auth.managePasskeys'),
      signInWithGoogle: () => request('auth.signInWithGoogle'),
      signOut: () => request('auth.signOut')
    },
    files: {
      list: (options) => request('files.list', { folder: options?.folder }),
      upload: (file, options) => new Promise((resolve, reject) => {
        const visibility = options && options.visibility;
        if (visibility !== undefined && visibility !== 'private' && visibility !== 'public' && visibility !== 'app-users') throw new Error('File visibility must be private or public.');
        const reader = new FileReader();
        reader.onerror = () => reject(reader.error);
        reader.onload = () => request('files.upload', {
          name: file.name,
          type: file.type,
          size: file.size,
          dataUrl: reader.result,
          folder: options?.folder,
          ...(visibility === undefined ? {} : { visibility })
        }).then(resolve, reject);
        reader.readAsDataURL(file);
      }),
      url: (fileId) => request('files.url', { fileId }),
      update: (fileId, options) => request('files.update', { fileId, visibility: options && options.visibility }),
      delete: (fileId) => request('files.delete', { fileId })
    }
  };
`;

function previewBootstrap(sdk: boolean): string {
  const clientName = sdk ? "konae-preview-app" : "konae-preview-reporter";
  return String.raw`
(() => {
  let sequence = 0;
  let connectionSequence = 0;
  let activeConnection;
  let markReady;
  const runtimeReady = new Promise((resolve) => { markReady = resolve; });

  function rpc(connection, method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = 'req_' + (++sequence);
      connection.pending.set(id, { resolve, reject });
      try {
        connection.port.postMessage({ jsonrpc: '2.0', id, method, params: { ...params, _meta: { 'konae/capability': connection.capability } } });
      } catch (error) {
        connection.pending.delete(id);
        reject(error);
      }
    });
  }

  async function callTool(name, args) {
    await runtimeReady;
    const result = await rpc(activeConnection, 'tools/call', { name, arguments: args });
    if (result.isError) throw new Error(result.content?.[0]?.text || 'Preview tool failed');
    return result.structuredContent.result;
  }

  addEventListener('message', (event) => {
    if (event.source !== parent || !event.ports[0]) return;
    const message = event.data;
    if (!message || message.channel !== 'konae-runtime' || message.type !== 'connect') return;
    const connection = { port: event.ports[0], capability: message.capability, pending: new Map(), order: ++connectionSequence };
    connection.port.onmessage = ({ data: response }) => {
      if (!response || response.jsonrpc !== '2.0') return;
      const handler = connection.pending.get(response.id);
      if (!handler) return;
      connection.pending.delete(response.id);
      if (response.error) handler.reject(new Error(response.error.message || 'Preview MCP failed'));
      else handler.resolve(response.result);
    };
    connection.port.start();
    rpc(connection, 'initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: ${JSON.stringify(clientName)}, version: '0.1.0' } }).then(() => {
      connection.port.postMessage({ jsonrpc: '2.0', method: 'notifications/initialized', params: { _meta: { 'konae/capability': connection.capability } } });
      if (activeConnection && activeConnection.order > connection.order) return;
      activeConnection = connection;
      markReady();
    }).catch(() => {});
  });

  let reporting = false;
  function report(kind, message, stack) {
    if (reporting) return;
    reporting = true;
    try {
      const box = document.createElement('pre');
      box.dataset.konaeError = kind;
      box.style.cssText = 'margin:20px;padding:16px;background:#3b1717;color:#ffdede;white-space:pre-wrap';
      box.textContent = message + (stack ? '\n\n' + stack : '');
      (document.body ?? document.documentElement).appendChild(box);
      callTool('preview_error', { kind, message, stack }).catch(() => {});
    } finally {
      reporting = false;
    }
  }

  addEventListener('error', (event) => {
    const error = event.error;
    report('error', event.message || String(error), error && error.stack);
  });
  addEventListener('unhandledrejection', (event) => {
    const reason = event.reason;
    report('unhandledrejection', reason && reason.message ? reason.message : String(reason), reason && reason.stack);
  });

  ${sdk ? previewSdk : ""}
  try {
    if (parent && parent !== window) parent.postMessage({ channel: 'konae-runtime', type: 'hello' }, '*');
  } catch {}
})();`;
}

export const runtimeClient = previewBootstrap(true);
export const previewReporter = previewBootstrap(false);

export function createPreviewDocument(project: MiniAppProject, runtimeSuffix = ""): string {
  const sdk = sdkRequired(project.modules, project.files, project.manifest.visibility as string | undefined);
  const assets = new Map<string, string>();
  const stylesheets = new Map<string, string>();
  const stylesheetDecoder = new TextDecoder("utf-8", { fatal: true });
  for (const source of Object.keys(project.files)) {
    if (!source.startsWith("public/") && !source.endsWith(".css")) continue;
    const served = servedPath(source);
    const bytes = sourceBytes(project, source);
    if (served && source.startsWith("public/")) assets.set(served, assetDataUrl(served, bytes));
    if (source.endsWith(".css")) {
      try { stylesheets.set(served ?? source, stylesheetDecoder.decode(bytes)); } catch {}
    }
  }
  const document = renderCapsuleDocument({
    body: project.files["index.html"] ?? "",
    styles: project.files["styles.css"] ?? "",
    script: project.files["app.js"] ?? "",
    runtime: (sdk ? runtimeClient : "") + runtimeSuffix,
    reporter: sdk ? "" : previewReporter, bootstrapInHead: true });
  return rewritePreviewAssets(document, assets, stylesheets);
}

function rewritePreviewAssets(document: string, assets: Map<string, string>, stylesheets: Map<string, string>): string {
  const rewriteCss = (css: string, from: string, visited = new Set<string>()): string => {
    let output = css.replace(/@import\s+(?:url\(\s*)?(["'])([^"']+)\1\s*\)?([^;]*);/gi, (whole, quote, raw, suffix) => {
      const target = resolveReferenceOrNull(raw, from);
      const sheet = target && stylesheets.get(target);
      if (!sheet || visited.has(target)) return whole;
      const imported = rewriteCss(sheet, target, new Set(visited).add(target));
      const media = suffix.trim();
      return media ? `@media ${media}{${imported}}` : imported;
    });
    output = output.replace(/url\(\s*(?:"([^"]*)"|'([^']*)'|([^)]*?))\s*\)/gi, (whole, double, single, bare) => {
      const raw = (double ?? single ?? bare ?? "").trim();
      const target = previewAsset(raw, from, assets);
      if (!target) return whole;
      const quote = double !== undefined ? '"' : single !== undefined ? "'" : "";
      return `url(${quote}${target}${quote})`;
    });
    return output;
  };

  const rewriteMarkup = (markup: string) => markup.replace(/<(?!script\b)([a-z][\w-]*)(\s[^<>]*?)?>/gi, (_tag, name: string, attributes = "") => {
    const kind = name.toLowerCase();
    const rel = readAttribute(attributes, "rel") ?? "";
    const href = readAttribute(attributes, "href");
    if (kind === "link" && rel.toLowerCase().split(/\s+/).includes("stylesheet") && href) {
      const target = resolveReferenceOrNull(href, "index.html");
      const sheet = target && stylesheets.get(target);
      if (target !== null && typeof sheet === "string") {
        const media = readAttribute(attributes, "media");
        const disabled = hasBooleanAttribute(attributes, "disabled");
        if (!disabled) return `<style${media === undefined ? "" : ` media="${escapeAttribute(media)}"`}>${rewriteCss(sheet, target)}</style>`;
        const restoredMedia = media ?? "";
        return `<style media="not all" data-konae-media="${escapeAttribute(restoredMedia)}">${rewriteCss(sheet, target)}</style><script>var style=document.currentScript.previousElementSibling;style.media=style.dataset.konaeMedia;style.disabled=true</script>`;
      }
    }
    const isIcon = kind === "link" && /(?:^|\s)(?:icon|apple-touch-icon|mask-icon)(?:\s|$)/i.test(rel);
    const permitted = kind === "img" || kind === "source" || isIcon;
    let next = attributes;
    if (permitted) {
      next = next.replace(/(^|\s)(src|href)(\s*=\s*)("[^"]*"|'[^']*'|[^\s>]+)/gi, (attribute: string, prefix: string, key: string, separator: string, quoted: string) => {
        if (key.toLowerCase() === "href" && !isIcon) return attribute;
        const quote = quoted[0] === '"' || quoted[0] === "'" ? quoted[0] : "";
        const raw = quote ? quoted.slice(1, -1) : quoted;
        const target = previewAsset(raw, "index.html", assets);
        return target ? `${prefix}${key}${separator}${quote}${target}${quote}` : attribute;
      });
      next = next.replace(/(^|\s)(srcset)(\s*=\s*)("[^"]*"|'[^']*'|[^\s>]+)/gi, (attribute: string, prefix: string, key: string, separator: string, quoted: string) => {
        const quote = quoted[0] === '"' || quoted[0] === "'" ? quoted[0] : "";
        const value = quote ? quoted.slice(1, -1) : quoted;
        const updated = rewriteSrcset(value, (raw) => previewAsset(raw, "index.html", assets));
        return `${prefix}${key}${separator}${quote}${updated}${quote}`;
      });
    }
    next = next.replace(/(^|\s)(style)(\s*=\s*)("[^"]*"|'[^']*')/gi, (_attribute: string, prefix: string, key: string, separator: string, quoted: string) => {
      const quote = quoted[0];
      return `${prefix}${key}${separator}${quote}${rewriteCss(quoted.slice(1, -1), "index.html")}${quote}`;
    });
    return `<${name}${next}>`;
  }).replace(/<style\b([^>]*)>([\s\S]*?)<\/style\s*>/gi, (_whole, attributes, css) => `<style${attributes}>${rewriteCss(css, "index.html")}</style>`);
  return document.split(/(<script\b[\s\S]*?<\/script\s*>)/gi).map((part, index) => index % 2 ? part : rewriteMarkup(part)).join("");
}

function readAttribute(attributes: string, name: string): string | undefined {
  const match = new RegExp(`(?:^|\\s)${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)'|([^\\s>]+))`, "i").exec(attributes);
  return match?.[1] ?? match?.[2] ?? match?.[3];
}

function hasBooleanAttribute(attributes: string, name: string): boolean {
  return new RegExp(`(?:^|\\s)${name}(?:\\s|=|$)`, "i").test(attributes);
}

function escapeAttribute(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
}

function resolveReferenceOrNull(raw: string, from: string): string | null {
  try { return resolveReference(raw, from); } catch { return null; }
}

function rewriteSrcset(value: string, asset: (raw: string) => string | null): string {
  let output = "";
  let cursor = 0;
  while (cursor < value.length) {
    const prefix = /^[\s,]*/.exec(value.slice(cursor))?.[0] ?? "";
    output += prefix;
    cursor += prefix.length;
    if (cursor === value.length) break;
    const start = cursor;
    while (cursor < value.length && !/\s/.test(value[cursor])) cursor += 1;
    const token = value.slice(start, cursor);
    const trailing = /,+$/.exec(token)?.[0] ?? "";
    const raw = trailing ? token.slice(0, -trailing.length) : token;
    output += asset(raw) ?? raw;
    output += trailing;
    if (trailing) continue;
    const descriptorStart = cursor;
    while (cursor < value.length && value[cursor] !== ",") cursor += 1;
    output += value.slice(descriptorStart, cursor);
  }
  return output;
}

function previewAsset(raw: string, from: string, assets: Map<string, string>): string | null {
  const target = resolveReferenceOrNull(raw, from);
  if (target === null) return null;
  const asset = assets.get(target);
  if (!asset) return null;
  const fragmentAt = raw.indexOf("#");
  return fragmentAt === -1 ? asset : `${asset}${raw.slice(fragmentAt)}`;
}
