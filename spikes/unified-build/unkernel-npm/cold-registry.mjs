import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

export async function probe({ createKernel, directBackend, MemoryFs }, distro, tools, fixture) {
  const registry = "registry.npmjs.org";
  const tcp = directBackend();
  let connections = 0;
  const net = {
    async lookup(name) {
      return name === registry ? ["198.18.0.1"] : [];
    },
    connect({ host, port }, events) {
      assert.ok(host === registry || host === "198.18.0.1", host);
      assert.equal(port, 443);
      connections++;
      return tcp.connect({ host: registry, port }, events);
    },
    close() { tcp.close(); }
  };
  const assets = { "tools.tgz": await readFile(tools) };
  for (const name of ["package.json", "package-lock.json", "index.html", "prepare.mjs", "main.ts"]) {
    assets[name] = await readFile(new URL(name, fixture));
  }
  assets["ping.ts"] = await readFile(new URL("functions/ping.ts", fixture));
  const manifests = Object.fromEntries(["tools.tgz", "package.json", "package-lock.json"].map(name => [name, assets[name]]));
  const handoff = new MemoryFs();
  const setup = `
  mkdir -p /tmp/tools /tmp/home /tmp/app/functions
  tar xzf /inputs/tools.tgz -C /tmp/tools
  ln -s ../lib/node_modules/npm/bin/npm-cli.js /tmp/tools/bin/npm
  cp /inputs/package*.json /tmp/app/
  `;
  const stageSources = `
  cp /inputs/index.html /inputs/main.ts /inputs/prepare.mjs /tmp/app/
  cp /inputs/ping.ts /tmp/app/functions/
  `;
  const env = "export PATH=/tmp/tools/bin:/usr/bin:/bin HOME=/tmp/home npm_config_cache=/tmp/cache npm_config_fetch_retries=0 npm_config_audit=false npm_config_fund=false; ";
  const report = { phasesMs: {} };
  async function run(vm, phase, command, expected = 0) {
    const started = performance.now();
    const result = await vm.exec("sh", ["-ec", env + command], { maxBuffer: 1024 * 1024 });
    report.phasesMs[phase] = Math.round(performance.now() - started);
    assert.equal(result.exitCode, expected, phase + "\n" + result.stderr.slice(-3000));
    return result;
  }
  const timeout = setTimeout(() => process.exit(124), 6 * 60_000);
  const sha = bytes => createHash("sha256").update(bytes).digest("hex");
  try {
    const online = await createKernel({ distro, net, memoryMiB: 1024, mounts: {
      "/inputs": { fs: manifests, readOnly: true }, "/transfer": handoff
    } });
    try {
      await run(online, "stageOnline", setup);
      report.versions = (await run(online, "versions", "node -v && npm -v && uname -m")).stdout.trim().split("\n");
      const install = await run(online, "coldCi", `
        cd /tmp/app
        test ! -e /tmp/cache
        npm ci --ignore-scripts --loglevel=http 2>/tmp/install.log || { tail -12 /tmp/install.log >&2; exit 1; }
        test -f node_modules/vite/package.json && test ! -e message.json
        grep -c 'http fetch GET 200 https://registry.npmjs.org/.*[.]tgz.*(cache miss)' /tmp/install.log
        tar czf /transfer/cache.tgz -C /tmp/cache _cacache
      `);
      report.tarballCacheMisses = Number(install.stdout.trim().split("\n").at(-1));
      assert.ok(report.tarballCacheMisses > 0 && connections > 0);
      report.connectionsDuringCi = connections;
      const edit = await run(online, "edit", `
        mkdir /tmp/edit && cd /tmp/edit && echo '{"private":true}' >package.json
        npm install --save-exact --ignore-scripts escape-string-regexp@5.0.0
        node -e "const a=require('./package.json'), b=require('./package-lock.json'); if(a.dependencies['escape-string-regexp']!=='5.0.0'||!b.packages['node_modules/escape-string-regexp'].integrity)process.exit(1)"
        node -p "require('./package-lock.json').packages['node_modules/escape-string-regexp'].version"
      `);
      report.editedVersion = edit.stdout.trim().split("\n").at(-1);
      assert.equal(report.editedVersion, "5.0.0");
    } finally { online.stop(); }
    const offline = await createKernel({ distro, memoryMiB: 1024, mounts: {
      "/inputs": { fs: assets, readOnly: true }, "/transfer": { fs: handoff, readOnly: true }
    } });
    try {
      await run(offline, "stageOffline", setup + stageSources + "test ! -e /sys/class/net/eth0; mkdir /tmp/cache; tar xzf /transfer/cache.tgz -C /tmp/cache");
      const failure = await run(offline, "missingCache", "cd /tmp/app && npm ci --offline --cache /tmp/empty", 1);
      assert.match(failure.stderr, /ENOTCACHED/);
      await run(offline, "noOutputsAfterFailure", "cd /tmp/app && test ! -e dist && test ! -e server");
      for (let n = 1; n <= 2; n++) {
        const ci = await run(offline, "offlineCi" + n, "cd /tmp/app && rm -rf dist server message.json && npm ci --offline --foreground-scripts && test -f message.json");
        assert.match(ci.stdout, /esbuild@0\.25\.12 postinstall/);
        await run(offline, "build" + n, "cd /tmp/app && npm run build");
        const readback = await run(offline, "readback" + n, `cd /tmp/app
          grep -q '<script' dist/index.html
          grep -q 'App compilada en Unkernel' dist/assets/*.js
          node --input-type=module -e "import {handle} from './server/ping.mjs'; if ((await handle(new Request('https://fixture.test/api/ping')).json()).message !== 'pong') process.exit(1)"
          sha256sum dist/index.html dist/assets/*.js server/ping.mjs`);
        const hashes = Object.fromEntries(readback.stdout.trim().split("\n").map(line => {
          const [digest, name] = line.trim().split(/\s+/);
          assert.match(digest, /^[0-9a-f]{64}$/);
          return [name, digest];
        }));
        assert.equal(Object.keys(hashes).length, 3);
        for (const [name, digest] of Object.entries(hashes)) {
          assert.match(name, /^(dist\/(index\.html|assets\/index-[\w-]+\.js)|server\/ping\.mjs)$/);
          const file = await offline.exec("base64", ["-w0", "/tmp/app/" + name], { maxBuffer: 1024 * 1024 });
          assert.equal(file.exitCode, 0);
          assert.equal(sha(Buffer.from(file.stdout, "base64")), digest);
        }
        if (n === 1) report.files = hashes;
        else assert.deepEqual(hashes, report.files);
      }
      const broken = await run(offline, "badRecipe", `cd /tmp/app
        rm -rf dist server
        echo 'export function {' >functions/ping.ts
        npm run build`, 1);
      assert.match(broken.stderr, /functions\/ping\.ts/);
      await run(offline, "readbackPartial", "cd /tmp/app && test -f dist/index.html && test ! -f server/ping.mjs");
      report.partialAfterError = { exit: 1, web: true, server: false };
      report.lockSha256 = sha(assets["package-lock.json"]);
      report.failure = { code: 1, error: "ENOTCACHED", outputs: [] };
      console.log(JSON.stringify(report, null, 2));
    } finally { offline.stop(); }
  } finally { clearTimeout(timeout); }
}

if (import.meta.main) {
  const [sdk, distro, tools] = process.argv.slice(2);
  if (!tools) throw Error("Pass unkernel/dist/node.mjs, Debian .erofs and node-tools.tgz");
  await probe(await import(pathToFileURL(path.resolve(sdk))), distro, tools, new URL("./fixture/", import.meta.url));
}
