#!/bin/sh
set -eu

if [ "$#" != 2 ]; then
  echo "Usage: $0 LINUX_TOOLS BUILT_MANAGED_BUILD_FIXTURE" >&2
  exit 2
fi
tools=$(cd "$1" && pwd)
app=$(cd "$2" && pwd)
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
runtime=ghcr.io/danibram/konae@sha256:4c0eb2fdfb1a6b84806a440072991f8f1faf28670f229f35bb16ed6353bcec50
container=$(docker run -d --platform linux/arm64 -p 127.0.0.1::8787 \
  -e KONAE_DATA_DIR=/kernel -e KONAE_KERNEL_PORT=8787 \
  -e KONAE_HOST_SUFFIX=localhost -e KONAE_PUBLIC_ORIGIN=http://localhost:8787 \
  -e KONAE_MAIL_TRANSPORT=development -e KONAE_FUNCTIONS_RUNNER_KIND=wasm \
  --tmpfs /kernel:rw,exec,size=1g -v "$app:/seed:ro" -v "$tools:/usr/local/lib/konae:ro" \
  -v "$repo/ops/kernel-entrypoint.sh:/entrypoint:ro" --entrypoint sh "$runtime" -ec '
    folder=/kernel/apps/managed_build_fixture
    mkdir -p "$folder"
    cd /seed
    tar --exclude=node_modules -cf /tmp/app.tar app dist server konae.json
    tar -xf /tmp/app.tar -C "$folder"
    chown -R 10001:10001 "$folder"
    exec sh /entrypoint
  ')
cleanup() {
  result=$?
  if [ "$result" -ne 0 ]; then docker logs "$container" >&2 || true; fi
  docker rm -f "$container" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
url=http://$(docker port "$container" 8787/tcp)
host=managed-build-fixture.localhost
attempt=0
until curl -fs --max-time 2 "$url/_konae/health" >/dev/null; do
  [ "$(docker inspect -f '{{.State.Running}}' "$container")" = true ] || exit 1
  attempt=$((attempt + 1))
  [ "$attempt" -lt 180 ] || { echo "Kernel readiness timed out" >&2; exit 1; }
  sleep 1
done
BASE_URL="$url" APP_HOST="$host" bun - <<'JS'
import assert from "node:assert/strict";

const host = process.env.APP_HOST;
function request(path, options = {}) {
  return fetch(process.env.BASE_URL + path, {
    ...options,
    headers: { Host: host, Origin: "http://" + host, ...options.headers },
    signal: AbortSignal.timeout(45000),
  });
}

const page = await request("/");
assert.equal(page.status, 200);
assert.match(await page.text(), /Build review/);
const hello = await request("/api/hello");
assert.equal(hello.status, 200);
const reply = await hello.json();
assert.deepEqual(reply, { message: "Reviewed app", path: "/api/hello" });
console.log("GET /api/hello", hello.status, JSON.stringify(reply));

const anonymous = await request("/api/member");
assert.equal(anonymous.status, 401);
assert.equal((await anonymous.json()).code, "authentication-required");
const signup = await request("/_konae/auth/signup", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ email: crypto.randomUUID() + "@example.test", password: crypto.randomUUID() }),
});
assert.equal(signup.status, 200);
const cookie = signup.headers.get("set-cookie")?.split(";")[0];
assert.ok(cookie);
const member = await request("/api/member", { headers: { Cookie: cookie } });
assert.equal(member.status, 200);
assert.deepEqual(await member.json(), { alphabetLength: 64 });
console.log("GET /api/member", "anonymous", anonymous.status, "signed-in", member.status);
JS
docker top "$container" | grep 'functions-runner-wasm --function-worker'
installed=$(docker exec "$container" sha256sum /kernel/apps/managed_build_fixture/server/hello.mjs)
expected=$(shasum -a 256 "$app/server/hello.mjs")
test "${installed%% *}" = "${expected%% *}"
docker exec "$container" sha256sum /usr/local/lib/konae/kernel
printf '%s\n' "$installed"
