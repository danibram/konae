export const inputs = ["node-tools.tgz", "npm-cache.tgz", "sources.tgz"];

export async function build(createKernel, distro, assets, profile = "fixture") {
  const started = performance.now();
  const phases = {};
  const vm = await createKernel({
    distro, memoryMiB: 1024, mounts: { "/input": { fs: assets, readOnly: true } }
  });
  const env = "export PATH=/tmp/tool/bin:$PATH HOME=/tmp/user LANG=C TZ=UTC; ";
  const npm = "node /tmp/tool/lib/node_modules/npm/bin/npm-cli.js";
  async function run(phase, command, options) {
    const start = performance.now();
    const res = await vm.exec("sh", ["-ec", env + command], options);
    phases[phase] = Math.round(performance.now() - start);
    if (res.exitCode !== 0) throw Error(phase + ": " + res.stderr + "\n" + res.stdout);
    console.info(phase + " " + phases[phase] + " ms");
    return res.stdout;
  }
  try {
    await run("prepare", [
      "mkdir /tmp/app /tmp/tool /tmp/cache /tmp/user",
      "tar xzf /input/sources.tgz -C /tmp/app",
      "tar xzf /input/node-tools.tgz -C /tmp/tool",
      "ln -s ../lib/node_modules/npm/bin/npm-cli.js /tmp/tool/bin/npm",
      "tar xzf /input/npm-cache.tgz -C /tmp/cache"
    ].join("\n"));
    await run("guestRules", "test ! -e /sys/class/net/eth0 && ! touch /input/test 2>/dev/null");
    const versions = await run("versions", "node -v && npm -v && uname -m");
    const install = " ci --offline --no-audit --no-fund --cache ";
    await run("install", "cd /tmp/app && " + npm + install + "/tmp/cache");
    await run("build", "cd /tmp/app && npm run build");
    const buildMs = Math.round(performance.now() - started);
    const files = {};
    const names = await run("list", [
      "cd /tmp/app",
      "test -d dist || test -d server",
      "for dir in dist server; do if test -d \"$dir\"; then find \"$dir\" -type f; fi; done | sort"
    ].join("\n"));
    for (const name of names.trim().split("\n")) {
      if (!/^(dist|server)\/[A-Za-z0-9_./-]+$/.test(name) || name.includes("..")) throw Error(name);
      const file = await vm.exec("base64", ["-w0", "/tmp/app/" + name], { maxBuffer: 1024 * 1024 });
      if (file.exitCode !== 0) throw Error(file.stderr);
      files[name] = file.stdout;
    }
    if (profile === "fixture") await run("emptyCache", [
      "mkdir /tmp/missing && cd /tmp/missing",
      "cp /tmp/app/package*.json .",
      "if npm" + install + "/tmp/empty > /tmp/missing.log 2>&1; then exit 1; fi",
      "grep ENOTCACHED /tmp/missing.log && test ! -e dist && test ! -e server"
    ].join("\n"));
    return { phases, buildMs, versions: versions.trim().split("\n"), files };
  } finally {
    vm.stop();
  }
}
