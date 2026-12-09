#!/usr/bin/env python3
"""CPU and minor faults per request for a function worker.

Runs each case as its own worker at N1 and at N2. CPU and minor faults are
(usage at N2 minus usage at N1) divided by (N2 - N1). Wall time is the N2
invocations. Deno, when given, boots with kind Init and the source bundles.
The wasm runner boots with kind InitPrepared and a precompiled component.
"""

import argparse
import json
import os
import select
import statistics
import struct
import subprocess
import tempfile
import threading
import time
from pathlib import Path

LIMITS = dict(heap_bytes=64 << 20, response_bytes=2 << 20, rss_bytes=256 << 20, operation_limit=64)
ROWS = [{"id": f"seed-{i:04d}", "value": "a" * 128} for i in range(20)]
POST = b'{"id":"12345678-1234-1234-1234-123456789abc","value":"x"}'
HONO = (
    'import { Hono } from "hono";\n'
    'import { TrieRouter } from "hono/router/trie-router";\n'
    "const app = new Hono({ router: new TrieRouter() });\n"
)
CASES = {
    "empty": {
        "source": 'export function handle() { return new Response("ok"); }\n',
        "method": "GET",
        "url": "https://function.invalid/api/empty",
        "status": 200,
        "body_has": "ok",
    },
    "hono-empty": {
        "source": HONO
        + 'app.get("/api/hono-empty", (c) => c.json({ ok: true }));\n'
        + "export const handle = (request, context) => app.fetch(request, context);\n",
        "method": "GET",
        "url": "https://function.invalid/api/hono-empty",
        "status": 200,
        "body_has": "ok",
    },
    "hono-post": {
        "source": HONO
        + 'app.post("/api/hono-post", async (c) => { const { id, value } = await c.req.json();\n'
        + '  if (typeof id !== "string" || id.length !== 36 || typeof value !== "string") return c.json({ error: "invalid_input" }, 400);\n'
        + "  return c.json({ id }, 201); });\n"
        + "export const handle = (request, context) => app.fetch(request, context);\n",
        "method": "POST",
        "url": "https://function.invalid/api/hono-post",
        "body": POST,
        "status": 201,
        "body_has": "12345678-1234-1234-1234-123456789abc",
    },
    "read": {
        "source": "export async function handle(_request, context) {\n"
        + "  const rows = await context.actions.call('member.read', {});\n"
        + "  return Response.json(rows);\n"
        + "}\n",
        "method": "GET",
        "url": "https://function.invalid/api/records/member",
        "status": 200,
        "body_has": "seed-0000",
        "action": "member.read",
        "result": {"Ok": ROWS},
    },
    "write": {
        "source": "export async function handle(request, context) {\n"
        + "  const body = await request.json();\n"
        + "  await context.actions.call('member.write', body);\n"
        + "  return Response.json({ ok: true });\n"
        + "}\n",
        "method": "POST",
        "url": "https://function.invalid/api/records/member",
        "body": POST,
        "status": 200,
        "body_has": "ok",
        "action": "member.write",
        "result": {"Ok": {"changes": 1}},
    },
    "empty-probe": {
        "source": "export async function handle(_request, context) {\n"
        + "  const response = new Response('ok');\n"
        + "  await context.actions.call('probe.touch', {});\n"
        + "  return response;\n"
        + "}\n",
        "method": "GET",
        "url": "https://function.invalid/api/empty-probe",
        "status": 200,
        "body_has": "ok",
        "action": "probe.touch",
        "result": {"Ok": None},
    },
}
PROBE_CASES = {"empty-probe", "read", "write"}


def encode_json(message):
    data = json.dumps(message, separators=(",", ":")).encode()
    return struct.pack("!I", len(data)) + data


def encode_body_chunk(capability, sequence, data, done):
    header = json.dumps(
        {
            "kind": "BodyChunk",
            "capability": capability,
            "sequence": sequence,
            "body_len": len(data),
            "done": done,
        },
        separators=(",", ":"),
    ).encode()
    payload_len = 5 + len(header) + len(data)
    return struct.pack("!I", payload_len) + bytes([0xFF]) + struct.pack("!I", len(header)) + header + data


def read_exact(fd, size, deadline):
    message = bytearray()
    while len(message) < size:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
            raise TimeoutError("runner did not send a frame")
        chunk = os.read(fd, size - len(message))
        if not chunk:
            raise RuntimeError("runner closed stdout")
        message.extend(chunk)
    return bytes(message)


def receive(proc, timeout):
    fd = proc.stdout.fileno()
    deadline = time.monotonic() + timeout
    length = struct.unpack("!I", read_exact(fd, 4, deadline))[0]
    return json.loads(read_exact(fd, length, deadline))


def send(proc, message):
    proc.stdin.write(encode_json(message))
    proc.stdin.flush()


def finish(proc):
    proc.stdin.close()
    _pid, status, usage = os.wait4(proc.pid, 0)
    proc.returncode = os.waitstatus_to_exitcode(status)
    return usage.ru_utime + usage.ru_stime, usage.ru_minflt


def dirty_snapshot(pid, needle):
    maps = Path(f"/proc/{pid}/maps")
    pagemap = Path(f"/proc/{pid}/pagemap")
    if not maps.exists() or not pagemap.exists():
        return {"available": False}
    page = os.sysconf("SC_PAGE_SIZE")
    rows = []
    for line in maps.read_text().splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        start_s, end_s = parts[0].split("-")
        path = parts[-1] if len(parts) >= 6 else ""
        rows.append((int(start_s, 16), int(end_s, 16), parts[1], path))
    origin = next((i for i, row in enumerate(rows) if row[2] == "rw-p" and needle in row[3]), None)
    if origin is None:
        return {"available": True, "dirty_bytes": None, "regions": None, "reason": "mapping-not-found"}
    chosen = [rows[origin]]
    cursor = rows[origin][1]
    for start, end, perms, path in rows[origin + 1 :]:
        if start != cursor:
            break
        cursor = end
        if perms.startswith("r-x") and needle in path:
            continue
        chosen.append((start, end, perms, path))
    present_runs = 0
    present_pages = 0
    in_run = False
    with pagemap.open("rb") as handle:
        for start, end, _perms, _path in chosen:
            for address in range(start, end, page):
                handle.seek(address // page * 8)
                raw = handle.read(8)
                if len(raw) != 8:
                    break
                entry = int.from_bytes(raw, "little")
                present = (entry >> 63) & 1
                file_backed = (entry >> 61) & 1
                dirty = present and not file_backed
                if dirty and not in_run:
                    present_runs += 1
                in_run = bool(dirty)
                present_pages += dirty
    return {
        "available": True,
        "dirty_bytes": present_pages * page,
        "regions": present_runs,
    }


def invoke(proc, case, request_n, probe):
    spec = CASES[case]
    capability = {"generation": "floor", "request": request_n, "token": "fixture"}
    body = spec.get("body")
    payload = {
        "url": spec["url"],
        "method": spec["method"],
        "headers": [["accept", "application/json"], ["content-type", "application/json"]],
        "body_len": len(body) if body else 0,
        "actor": "floor-fixture",
    }
    started = time.perf_counter_ns()
    send(proc, {"kind": "Invoke", "capability": capability, "function": case, "input": payload})
    reads = 0
    offset = 0
    snapshot = None
    while True:
        message = receive(proc, 30)
        kind = message["kind"]
        if kind == "BodyRead":
            reads += 1
            if body is not None and offset < len(body):
                chunk = body[offset : offset + message["maximum"]]
                offset += len(chunk)
                done = offset == len(body)
            else:
                chunk = b""
                done = True
            proc.stdin.write(encode_body_chunk(capability, message["sequence"], chunk, done))
            proc.stdin.flush()
        elif kind == "Operation":
            if message["operation"] != "action" or message["args"]["name"] != spec["action"]:
                raise RuntimeError(f"unexpected operation {message}")
            if probe is not None and snapshot is None:
                snapshot = probe(proc.pid)
            send(
                proc,
                {
                    "kind": "OperationResult",
                    "capability": capability,
                    "sequence": message["sequence"],
                    "result": spec["result"],
                },
            )
        elif kind == "Reply":
            output = message["output"]
            if output["status"] != spec["status"] or spec["body_has"] not in output["body"]:
                raise RuntimeError(f"unexpected reply {output}")
            break
        elif kind == "Failure":
            raise RuntimeError(message)
        else:
            raise RuntimeError(f"unexpected frame {message}")
    wall = (time.perf_counter_ns() - started) / 1e6
    return wall, reads, snapshot


def open_worker(binary, init, files):
    proc = subprocess.Popen(
        [binary, "--function-worker"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        pass_fds=tuple(handle.fileno() for handle in files),
        env=dict(os.environ, KONAE_INTERNAL_FUNCTIONS_SANDBOX="disabled"),
    )
    errors = bytearray()

    def drain():
        while True:
            chunk = proc.stderr.read(1024)
            if not chunk:
                break
            errors.extend(chunk)
            if len(errors) > 8000:
                del errors[: len(errors) - 8000]

    threading.Thread(target=drain, daemon=True).start()
    try:
        send(proc, init)
        ready = receive(proc, 60)
        if ready.get("kind") != "Ready":
            raise RuntimeError(ready)
    except BaseException:
        proc.kill()
        proc.wait()
        tail = errors.decode("utf-8", "replace")
        raise RuntimeError(tail or "runner failed during init")
    return proc, errors


def run_count(binary, init, files, case, count, sample_at, needle):
    proc, errors = open_worker(binary, init, files)
    walls = []
    reads = []
    probes = {}
    try:
        for index in range(1, count + 1):
            probe = (lambda pid, name=needle: dirty_snapshot(pid, name)) if index in sample_at else None
            wall, body_reads, snapshot = invoke(proc, case, index, probe)
            walls.append(wall)
            reads.append(body_reads)
            if snapshot is not None:
                probes[str(index)] = snapshot
        cpu, faults = finish(proc)
    except BaseException as error:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        tail = errors.decode("utf-8", "replace")
        raise RuntimeError(f"{error}\n{tail}") from error
    return {"cpu": cpu, "faults": faults, "walls": walls, "reads": reads, "probes": probes}


def compile_cases(runner, preparer, cases, modules, dest):
    dest.mkdir(parents=True, exist_ok=True)
    if modules is not None:
        link = dest / "node_modules"
        if not link.exists():
            link.symlink_to(Path(modules), target_is_directory=True)
    compiled = {}
    for case in cases:
        source = dest / f"{case}.mjs"
        source.write_text(CASES[case]["source"])
        prepare_input = source
        # The preparer refuses a static import. Bundle package imports the way
        # an app export does, then prepare the single file.
        if "import " in CASES[case]["source"]:
            if modules is None:
                raise SystemExit(f"{case} imports a package; pass --modules")
            bundled = dest / f"{case}.bundle.mjs"
            subprocess.run(
                ["bun", "build", str(source), "--outfile", str(bundled), "--packages=bundle"],
                check=True,
                timeout=60,
            )
            prepare_input = bundled
        component = dest / f"{case}.wasm"
        reply = json.loads(
            subprocess.check_output(
                [preparer, "prepare", "--input", str(prepare_input), "--output", str(component)],
                text=True,
                timeout=180,
            )
        )
        if reply.get("status") != "ok":
            raise RuntimeError(reply)
        cwasm = dest / f"{case}.cwasm"
        with component.open("rb") as stream:
            subprocess.run([runner, "--compile-component", str(cwasm)], stdin=stream, timeout=180, check=True)
        compiled[case] = {"file": cwasm.open("rb"), "source": prepare_input.read_text()}
    return compiled


def wasm_init(binary, handle, case):
    abi = subprocess.check_output([binary, "--functions-ipc-abi"], text=True).strip()
    return {
        "kind": "InitPrepared",
        "abi": abi,
        "generation": "floor",
        "limits": LIMITS,
        "components": {case: handle.fileno()},
    }


def deno_init(binary, case, source):
    abi = subprocess.check_output([binary, "--functions-ipc-abi"], text=True).strip()
    return {
        "kind": "Init",
        "abi": abi,
        "generation": "floor",
        "limits": LIMITS,
        "bundles": {case: source},
    }


def percentile(samples, rank):
    if len(samples) == 1:
        return samples[0]
    return statistics.quantiles(samples, n=100, method="inclusive")[rank]


def one_case(binary, init, files, case, n1, n2, needle):
    sample_at = {1, 50} if case in PROBE_CASES else set()
    small = run_count(binary, init, files, case, n1, set(), needle)
    large = run_count(binary, init, files, case, n2, sample_at, needle)
    span = n2 - n1
    return {
        "cpu_ms": (large["cpu"] - small["cpu"]) / span * 1000,
        "faults": (large["faults"] - small["faults"]) / span,
        "wall_p50": statistics.median(large["walls"]),
        "wall_p95": percentile(large["walls"], 94),
        "body_reads": statistics.mean(large["reads"]),
        "probes": large["probes"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--variant", action="append", required=True, help="name=runner,preparer")
    parser.add_argument("--cases", default="empty,hono-empty,hono-post,read,write,empty-probe")
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--n1", type=int, default=50)
    parser.add_argument("--n2", type=int, default=450)
    parser.add_argument("--deno", type=Path)
    parser.add_argument("--modules", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.n2 <= args.n1:
        raise SystemExit("n2 must be greater than n1")
    cases = args.cases.split(",")
    unknown = [case for case in cases if case not in CASES]
    if unknown:
        raise SystemExit(f"unknown cases: {unknown}")
    variants = []
    for item in args.variant:
        name, pair = item.split("=", 1)
        runner, preparer = pair.split(",")
        variants.append((name, Path(runner), Path(preparer)))
    order = [variants[index % len(variants)] for index in range(args.rounds)]
    rounds = []
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        compiled = {}
        for name, runner, preparer in variants:
            key = (str(runner), str(preparer))
            if key not in compiled:
                compiled[key] = compile_cases(runner, preparer, cases, args.modules, root / name)
        for index, (name, runner, preparer) in enumerate(order, start=1):
            print(f"round {index} {name}", flush=True)
            built = compiled[(str(runner), str(preparer))]
            measured = {}
            for case in cases:
                print(f"  {case}", flush=True)
                handle = built[case]["file"]
                measured[case] = one_case(
                    str(runner),
                    wasm_init(str(runner), handle, case),
                    [handle],
                    case,
                    args.n1,
                    args.n2,
                    handle.name,
                )
                row = measured[case]
                print(
                    f"    cpu {row['cpu_ms']:.4f} ms  faults {row['faults']:.2f}  wall p50 {row['wall_p50']:.3f}  body_reads {row['body_reads']:.2f}",
                    flush=True,
                )
            rounds.append({"round": index, "variant": name, "runner": "wasm", "cases": measured})
            if args.deno:
                deno_cases = {}
                for case in cases:
                    print(f"  deno {case}", flush=True)
                    deno_cases[case] = one_case(
                        str(args.deno),
                        deno_init(str(args.deno), case, built[case]["source"]),
                        [],
                        case,
                        args.n1,
                        args.n2,
                        "",
                    )
                rounds.append({"round": index, "variant": name, "runner": "deno", "cases": deno_cases})
    empties = [row["cases"]["empty"]["cpu_ms"] for row in rounds if row["runner"] == "wasm" and "empty" in row["cases"]]
    diffs = [abs(right - left) for left, right in zip(empties, empties[1:])]
    summary = {
        "n1": args.n1,
        "n2": args.n2,
        "empty_consecutive_abs_median_ms": statistics.median(diffs) if diffs else None,
        "rounds": rounds,
    }
    args.out.write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({"empty_consecutive_abs_median_ms": summary["empty_consecutive_abs_median_ms"]}, indent=2))


if __name__ == "__main__":
    main()
