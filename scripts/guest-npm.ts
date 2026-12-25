import { createHash, randomUUID } from "node:crypto";
import dns from "node:dns/promises";
import { mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { BlockList, isIPv4 } from "node:net";
import path from "node:path";
import semver from "semver";
import { directBackend, type NetBackend } from "unkernel/node";
import { registryRelay } from "./guest-registry-relay";
import type { GuestRun } from "./guest-exec";
import type { DependencyEdit, GuestDependencyRoot } from "./guest-build-job";

type Options = {
  roots: GuestDependencyRoot[];
  toolchain: { distro: string; tools?: Uint8Array; bun?: Uint8Array; toolchainDigest: string };
  offline: boolean;
  cacheDir: string;
  signal: AbortSignal;
  runGuest: (options: GuestRun) => Promise<Uint8Array | undefined>;
};

const registry = "registry.npmjs.org";
const sections = ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"] as const;
const npmFlags = "--include=dev --include=optional --include=peer --workspaces=false --allow-git=none --no-update-notifier --no-audit --no-fund --strict-ssl --registry=https://registry.npmjs.org/";
const installHooks = ["preinstall", "install", "postinstall", "prepublish", "preprepare", "prepare", "postprepare"];
const packageName = /^(?:@[a-z0-9][a-z0-9._-]*\/)?[a-z0-9][a-z0-9._-]*$/i;

function validName(name: unknown): name is string {
  return typeof name === "string" && name.length <= 214 && packageName.test(name)
    && !["node_modules", "favicon.ico"].includes(name.toLowerCase());
}

function exactVersion(value: unknown): value is string {
  return typeof value === "string" && /^[0-9]/.test(value) && value === value.trim() && semver.valid(value) !== null;
}

function registrySpec(spec: unknown): boolean {
  if (typeof spec !== "string") return false;
  if (spec.startsWith("npm:")) {
    const target = spec.slice(4);
    const at = target.indexOf("@", 1);
    return at < 0 ? validName(target) : validName(target.slice(0, at)) && registryRange(target.slice(at + 1));
  }
  return registryRange(spec);
}

function registryRange(spec: string): boolean {
  if (spec.includes("||")) return spec.split("||").every(part => registryRange(part.trim()));
  if (/^[.]|[.](?:tgz|tar[.]gz|tar)$/i.test(spec)) return false;
  return semver.validRange(spec) !== null || /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(spec);
}

function object(value: unknown, where: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw Error(`${where} must be a JSON object.`);
  return value as Record<string, unknown>;
}

function parse(contents: string, where: string) {
  try {
    return object(JSON.parse(contents), where);
  } catch (error) {
    throw Error(`Invalid ${where}: ${error instanceof Error ? error.message : error}`);
  }
}

function dependencies(pkg: Record<string, unknown>, where: string) {
  const names: string[] = [];
  if ("workspaces" in pkg) throw Error(`${where}: npm workspaces are unsupported.`);
  for (const section of sections) {
    if (!(section in pkg)) continue;
    for (const [name, spec] of Object.entries(object(pkg[section], where + " " + section))) {
      if (!validName(name) || !registrySpec(spec)) throw Error(`${where}: ${name} must use a public npm package specifier.`);
      names.push(name);
    }
  }
  return names;
}

function validateOverrides(value: unknown, where: string) {
  for (const [key, spec] of Object.entries(object(value, where))) {
    const at = key.indexOf("@", 1);
    const name = at < 0 ? key : key.slice(0, at);
    if ((name !== "." && !validName(name)) || (at >= 0 && !registrySpec(key.slice(at + 1)))) {
      throw Error(`${where}: invalid override selector ${key}.`);
    }
    if (typeof spec === "string") {
      if (!registrySpec(spec) && !(spec.startsWith("$") && validName(spec.slice(1)))) {
        throw Error(`${where}: ${key} must use a public npm package specifier.`);
      }
    } else validateOverrides(spec, where + " " + key);
  }
}

function registryTarball(value: unknown) {
  if (typeof value !== "string") return false;
  try {
    const url = new URL(value);
    return url.origin === "https://" + registry && !url.username && !url.password && !url.search && !url.hash
      && value.startsWith("https://") && url.pathname.endsWith(".tgz");
  } catch {
    return false;
  }
}

function hasIntegrity(value: unknown) {
  if (typeof value !== "string") return false;
  return value.split(/\s+/).every(token => {
    const match = /^(sha1|sha256|sha384|sha512)-([A-Za-z0-9+/]+={0,2})$/.exec(token);
    if (!match) return false;
    const bytes = Buffer.from(match[2], "base64");
    const lengths: Record<string, number> = { sha1: 20, sha256: 32, sha384: 48, sha512: 64 };
    return bytes.toString("base64") === match[2] && bytes.byteLength === lengths[match[1]];
  });
}

function validateLegacyTree(tree: unknown, where: string) {
  for (const [name, data] of Object.entries(object(tree, where))) {
    const entry = object(data, where + " " + name);
    const alias = typeof entry.version === "string" && entry.version.startsWith("npm:") && registrySpec(entry.version);
    if (!validName(name) || (!exactVersion(entry.version) && !alias) || !registryTarball(entry.resolved) || !hasIntegrity(entry.integrity)) {
      throw Error(`${where}: invalid public npm dependency ${name}.`);
    }
    if (entry.requires !== undefined) dependencies({ dependencies: entry.requires }, where + " " + name);
    if (entry.dependencies !== undefined) validateLegacyTree(entry.dependencies, where + " " + name);
  }
}

function inspectRoot(root: GuestDependencyRoot, allowMissingLock: boolean) {
  if (root.dir !== "." && root.dir !== "app") throw Error("Unknown npm dependency root.");
  const where = root.dir + "/package.json";
  const pkg = parse(root.manifest, where);
  const names = dependencies(pkg, where);
  if ("overrides" in pkg) validateOverrides(pkg.overrides, where + " overrides");
  const scripts = object(pkg.scripts ?? {}, where + " scripts");
  const hooks = installHooks.some(key => typeof scripts[key] === "string" && scripts[key] !== "");
  if (root.lock === undefined) {
    if (names.length && !allowMissingLock) throw Error(`${where} declares ${names[0]} without a package-lock.json. Edit dependencies with npm to create the lock before building.`);
    return { root, pkg, names, hooks, packages: {} as Record<string, unknown> };
  }

  const file = root.dir + "/package-lock.json";
  const lock = parse(root.lock, file);
  if (lock.lockfileVersion !== 2 && lock.lockfileVersion !== 3) throw Error(`${file} requires npm lockfileVersion 2 or 3.`);
  if (lock.dependencies !== undefined) validateLegacyTree(lock.dependencies, file + " dependencies");
  const packages = object(lock.packages, file + " packages");
  for (const [location, value] of Object.entries(packages)) {
    const entry = object(value, file + " " + location);
    dependencies(entry, file + " " + location);
    if (location === "") continue;
    if (!location.startsWith("node_modules/") || !location.slice("node_modules/".length).split("/node_modules/").every(validName)) {
      throw Error(`${file}: invalid package location ${location}.`);
    }
    if (entry.link || !exactVersion(entry.version) || !registryTarball(entry.resolved) || !hasIntegrity(entry.integrity)) {
      throw Error(`${file}: ${location} requires an exact version, a public npm HTTPS tarball and its integrity.`);
    }
  }
  return { root, pkg, names, hooks, packages };
}

function inspect(roots: GuestDependencyRoot[]) {
  if (new Set(roots.map(root => root.dir)).size !== roots.length) throw Error("Duplicate npm dependency root.");
  return roots.map(root => inspectRoot(root, false));
}

const bunInstall = "/opt/konae/bin/bun install --frozen-lockfile --no-env-file --backend=hardlink --linker=hoisted --registry=https://registry.npmjs.org/";
const cacheRoot = (root: GuestDependencyRoot) => "/tmp/npm-cache/" + (root.dir === "." ? "recipe" : "app");

export function needsNodeForHooks(roots: GuestDependencyRoot[]) {
  return inspect(roots).some(({ hooks, packages }) => hooks ||
    Object.values(packages).some(entry => (entry as Record<string, unknown>).hasInstallScript === true));
}

export function offlineInstallScript(roots: GuestDependencyRoot[]) {
  return inspect(roots).flatMap(({ root, names, hooks, packages, pkg }) => {
    const commands: string[] = [];
    if (names.length || Object.keys(packages).some(Boolean)) {
      const dir = cacheRoot(root);
      commands.push(
        `(cd ${dir} && ${bunInstall} --offline --cache-dir ${dir}/cache)`,
        `if [ -d ${dir}/node_modules ]; then mv ${dir}/node_modules ${root.dir}/node_modules; fi`);
    }
    if (hooks) {
      const scripts = object(pkg.scripts, "scripts");
      for (const hook of installHooks) {
        if (typeof scripts[hook] === "string" && scripts[hook]) commands.push(`(cd ${root.dir} && npm run --offline --ignore-scripts ${hook})`);
      }
    }
    return commands;
  }).join("\n");
}

const reserved = new BlockList();
for (const cidr of ["0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "168.63.129.16/32", "169.254.0.0/16", "172.16.0.0/12",
  "192.0.0.0/24", "192.0.2.0/24", "192.88.99.0/24", "192.168.0.0/16", "198.18.0.0/15", "198.51.100.0/24",
  "203.0.113.0/24", "224.0.0.0/4", "240.0.0.0/4"]) {
  const [addr, bits] = cidr.split("/");
  reserved.addSubnet(addr, Number(bits));
}

const maxConnections = 4096;
const maxDownloadBytes = 512 * 1024 * 1024;

function registryNetwork(budget: AbortController): NetBackend {
  const relay = process.env.KONAE_BUILD_REGISTRY_SOCKET;
  const tcp = relay ? registryRelay(relay) : directBackend();
  let addresses: Promise<string[]> | undefined;
  let pinned: string | undefined;
  let connections = 0;
  let received = 0;
  return {
    async lookup(name) {
      if (name !== registry) return [];
      if (relay) {
        pinned = "198.18.0.1";
        return [pinned];
      }
      addresses ??= dns.resolve4(registry).then(records => {
        if (!records.length || records.some(addr => !isIPv4(addr) || reserved.check(addr))) {
          throw Error("The npm registry did not resolve to public IPv4 addresses.");
        }
        pinned = records[0];
        return ["198.18.0.1"];
      });
      return addresses;
    },
    connect({ host, port }, events) {
      if (!pinned || (host !== "198.18.0.1" && host !== registry) || port !== 443) {
        throw Error("Guest network permits only registry.npmjs.org:443.");
      }
      if (++connections > maxConnections) budget.abort(Error(`npm exceeded ${maxConnections} connections.`));
      budget.signal.throwIfAborted();
      return tcp.connect({ host: pinned, port }, {
...events, onData(data) { received += data.byteLength;
          if (received > maxDownloadBytes) budget.abort(Error(`npm exceeded ${maxDownloadBytes} download bytes.`));
          else events.onData(data);
        } });
    }, close() { tcp.close?.(); } };
}

function stage(root: GuestDependencyRoot, inputs: Record<string, Uint8Array>) {
  const prefix = root.dir === "." ? "recipe" : "app";
  const dir = "/tmp/npm-" + prefix;
  inputs[prefix + ".json"] = Buffer.from(root.manifest);
  const lines = [`mkdir -p ${dir}`, `cd ${dir}`, `cp /inputs/${prefix}.json package.json`];
  if (root.lock !== undefined) {
    inputs[prefix + "-lock.json"] = Buffer.from(root.lock);
    lines.push(`cp /inputs/${prefix}-lock.json package-lock.json`);
  }
  return lines.join("\n");
}

async function capture(options: Options, inputs: Record<string, Uint8Array>, command: string, file: string) {
  options.signal.throwIfAborted();
  const budget = new AbortController();
  const net = options.offline ? undefined : registryNetwork(budget);
  const signal = AbortSignal.any([options.signal, budget.signal]);
  try {
    const bytes = await options.runGuest({ distro: options.toolchain.distro, bun: options.toolchain.bun, inputs, net, signal, command, capture: file });
    signal.throwIfAborted();
    if (!bytes?.length) throw Error(`The npm guest returned no ${file}.`);
    return bytes;
  } catch (error) {
    signal.throwIfAborted();
    throw error;
  } finally {
    net?.close?.();
  }
}

function cacheFile(options: Options, roots: GuestDependencyRoot[]) {
  const ordered = [...roots].sort((a, b) => a.dir.localeCompare(b.dir));
  const identity = JSON.stringify(["bun-install-v1", bunInstall, maxConnections, maxDownloadBytes, options.toolchain.toolchainDigest,
    ordered.map(root => [root.dir, root.manifest, root.lock])]);
  return path.join(options.cacheDir, createHash("sha256").update(identity).digest("hex"));
}

async function readArchive(file: string, signal: AbortSignal) {
  let contents;
  try {
    contents = await readFile(file, { signal });
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return;
    throw error;
  }
  const bytes = contents.subarray(32);
  if (bytes.length && createHash("sha256").update(bytes).digest().equals(contents.subarray(0, 32))) return bytes;
}

export async function prepareNpmCache(options: Options): Promise<Uint8Array | undefined> {
  options.signal.throwIfAborted();
  const active = inspect(options.roots).filter(r => r.names.length || Object.keys(r.packages).some(Boolean));
  if (!active.length) return;
  const file = cacheFile(options, options.roots);
  const cached = await readArchive(file, options.signal);
  options.signal.throwIfAborted();
  if (cached) return cached;
  if (options.offline) {
    const needs = active.map(({ root, names }) => `${root.dir}/package-lock.json (${names.join(", ") || "locked packages"})`);
    throw Error(`Offline: no verified npm cache for ${needs.join("; ")}.`);
  }
  if (!options.toolchain.bun) throw Error("The dependency guest requires Bun.");
  const inputs: Record<string, Uint8Array> = {};
  const lines = active.flatMap(({ root, pkg, packages }) => {
    const dir = cacheRoot(root);
    const trustedDependencies = Object.entries(packages)
      .filter(([name, entry]) => name && (entry as Record<string, unknown>).hasInstallScript === true)
      .map(([name]) => name.split("node_modules/").at(-1));
    const manifest = JSON.stringify({
      ...Object.fromEntries(["name", "version", ...sections, "overrides"].map(key => [key, pkg[key]])),
      trustedDependencies,
    });
    return [
      stage({ ...root, manifest }, inputs),
      `echo 'bun install for ${root.dir} at ${registry}' >&2`,
      "/opt/konae/bin/bun pm migrate",
      "test -s bun.lock",
      `mkdir -p ${dir}/cache`,
      `${bunInstall} --ignore-scripts --cache-dir ${dir}/cache`,
      `cp bun.lock package.json ${dir}/`,
    ];
  });
  lines.push("tar czf /tmp/cache.tar.gz -C /tmp/npm-cache " + active.map(({ root }) => path.basename(cacheRoot(root))).join(" "));
  const archive = await capture(options, inputs, lines.join("\n"), "/tmp/cache.tar.gz");
  await mkdir(options.cacheDir, { recursive: true, mode: 0o700 });
  const temp = file + "." + randomUUID();
  try {
    const digest = createHash("sha256").update(archive).digest();
    await writeFile(temp, Buffer.concat([digest, archive]), { mode: 0o600, flag: "wx", signal: options.signal });
    options.signal.throwIfAborted();
    await rename(temp, file);
  } finally {
    await rm(temp, { force: true });
  }
  return archive;
}

export async function editGuestDependencies(options: Options & { edit: DependencyEdit }): Promise<{ manifest: string; lock: string }> {
  const edit = options.edit;
  if (edit.root !== "app" && edit.root !== "app/build") throw Error("Choose app or app/build for the dependency edit.");
  if (!validName(edit.package) || edit.package !== edit.package.toLowerCase() || !exactVersion(edit.version) || edit.version.length > 128) {
    throw Error("Choose a public npm package name and an exact version.");
  }
  const dir = edit.root === "app" ? "app" : ".";
  const matches = options.roots.filter(r => r.dir === dir);
  if (matches.length > 1) throw Error("Duplicate npm dependency root.");
  const root = matches[0] ?? { dir, manifest: "{}" };
  inspectRoot(root, true);
  if (!options.toolchain.tools) throw Error("The dependency editor requires npm.");
  const inputs: Record<string, Uint8Array> = { "tools.tgz": options.toolchain.tools, "edit.txt": Buffer.from(edit.package + "@" + edit.version) };
  const lines = [stage(root, inputs)];
  lines.push(`echo 'npm install for ${edit.root} at ${registry}' >&2`,
    `npm install --save-exact --ignore-scripts ${npmFlags} ${options.offline ? "--offline " : ""}-- "$(cat /inputs/edit.txt)"`,
    `node -e '
      const fs = require("node:fs");
      const manifest = fs.readFileSync("package.json", "utf8");
      const lock = fs.readFileSync("package-lock.json", "utf8");
      fs.writeFileSync("/tmp/edit.json", JSON.stringify({ manifest, lock }));
    '`);
  const bytes = await capture(options, inputs, lines.join("\n"), "/tmp/edit.json");
  const result = parse(new TextDecoder().decode(bytes), "npm edit result");
  if (typeof result.manifest !== "string" || typeof result.lock !== "string") throw Error("The npm edit requires a manifest and a lock.");
  const { manifest, lock } = result;
  const { pkg, packages } = inspectRoot({ dir, manifest, lock }, false);
  const entry = object(packages["node_modules/" + edit.package], edit.package + " lock entry");
  if (entry.version !== edit.version || !sections.some(section => pkg[section] && object(pkg[section], section)[edit.package] === edit.version)) {
    throw Error("The npm edit did not record the requested package version in both files.");
  }
  return { manifest, lock };
}
