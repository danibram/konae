#!/usr/bin/env python3
"""Join drive.py samples with Kernel and worker timing marks and split each warm request into phases."""
import glob
import json
import os
import statistics
import sys


def load_marks(timing_dir):
    marks = []
    for path in glob.glob(os.path.join(timing_dir, "*.jsonl")):
        source = os.path.basename(path).rsplit("-", 1)[0]
        for line in open(path):
            if line.strip():
                m = json.loads(line)
                m["src"] = source
                marks.append(m)
    marks.sort(key=lambda m: m["t"])
    return marks


def first(ms, ev):
    for m in ms:
        if m["ev"] == ev:
            return m["t"]
    return None


def last(ms, ev):
    for m in reversed(ms):
        if m["ev"] == ev:
            return m["t"]
    return None


def split(sample, ms):
    k = [m for m in ms if m["src"] == "kernel"]
    w = [m for m in ms if m["src"] != "kernel"]
    runner = {m["src"] for m in w}
    if len(runner) != 1:
        return None, "runner=%s" % sorted(runner)
    runner = runner.pop()
    wasm = runner.endswith("wasm")
    p = "w." if wasm else "d."
    t = {"t0": sample["t0"], "t1": sample["t1"]}
    for name in ["k.dispatch", "k.spawn_blocking", "k.blocking", "k.bundle", "k.run", "k.send", "k.reply", "k.run_done", "k.finished", "k.recorded"]:
        t[name] = first(k, name)
    for name in ["recv", "cmd", "dropped", "loaded", "store0", "inst0", "inst1", "instantiated", "handle0", "handle1", "post_return", "invoked", "send", "sent", "isolate", "module_loaded", "module_evaluated", "runtime_ready"]:
        t[p + name] = first(w, p + name)
    calls_in = [m["t"] for m in w if m["ev"] == ("w.hc_in" if wasm else "d.op_write")]
    calls_out = [m["t"] for m in w if m["ev"] == ("w.hc_out" if wasm else "d.op_back")]
    k_in = [m["t"] for m in k if m["ev"] == "k.op_recv"]
    k_out = [m["t"] for m in k if m["ev"] == "k.op_sent"]
    cb_in = [m["t"] for m in k if m["ev"] == "k.cb_in"]
    cb_out = [m["t"] for m in k if m["ev"] == "k.cb_out"]
    miss = [m for m in w if m["ev"] == "w.load_miss"]
    if len(calls_in) != len(calls_out):
        return None, "calls %d/%d" % (len(calls_in), len(calls_out))
    js_start = t["w.handle0"] if wasm else t["d.runtime_ready"]
    js_end = t["w.handle1"] if wasm else t["d.invoked"]
    if not calls_in:
        calls_in = calls_out = [js_end]
    worker_start = t[p + "cmd"]
    chain = [
        ("client_to_dispatch", t["t0"], t["k.dispatch"]),
        ("kernel_before_worker", t["k.dispatch"], t["k.send"]),
        ("ipc_invoke_in", t["k.send"], t[p + "cmd"]),
    ]
    if wasm:
        chain += [
            ("store_drop", t["w.cmd"], t["w.dropped"]),
            ("component_load", t["w.dropped"], t["w.loaded"]),
            ("store_new", t["w.loaded"], t["w.inst0"]),
            ("instantiate", t["w.inst0"], t["w.inst1"]),
            ("input_to_handle", t["w.inst1"], t["w.handle0"]),
        ]
    else:
        chain += [
            ("store_drop", t["d.cmd"], t["d.dropped"]),
            ("realm_build", t["d.dropped"], t["d.isolate"]),
            ("module_load", t["d.isolate"], t["d.module_loaded"]),
            ("module_eval", t["d.module_loaded"], t["d.module_evaluated"]),
            ("input_to_handle", t["d.module_evaluated"], t["d.runtime_ready"]),
        ]
    chain.append(("js_before_first_action", js_start, calls_in[0]))
    chain.append(("actions", calls_in[0], calls_out[-1]))
    chain += [
        ("js_after_last_action", calls_out[-1], js_end),
        ("worker_response", js_end, t[p + "sent"]),
        ("ipc_reply_out", t[p + "sent"], t["k.reply"]),
        ("kernel_finish", t["k.reply"], t["k.recorded"]),
        ("response_to_client", t["k.recorded"], t["t1"]),
    ]
    out = {}
    for name, a, b in chain:
        if a is None or b is None:
            return None, "missing " + name
        out[name] = (b - a) / 1e6
    # Detail inside the actions window.
    host = sum(o - i for i, o in zip(calls_in, calls_out)) / 1e6
    out["actions_host_calls"] = host
    out["actions_js_between"] = out["actions"] - host
    out["actions_kernel_callback"] = sum(o - i for i, o in zip(cb_in, cb_out)) / 1e6
    out["actions_kernel_op"] = sum(o - i for i, o in zip(k_in, k_out)) / 1e6
    out["action_count"] = len(calls_in)
    out["first_action_kernel_callback"] = (cb_out[0] - cb_in[0]) / 1e6 if cb_in else 0.0
    out["kernel_dispatch_to_blocking"] = (t["k.blocking"] - t["k.dispatch"]) / 1e6
    out["kernel_bundle"] = (t["k.bundle"] - t["k.blocking"]) / 1e6
    out["kernel_run_to_send"] = (t["k.send"] - t["k.run"]) / 1e6
    out["kernel_commit"] = (t["k.finished"] - t["k.run_done"]) / 1e6
    out["load_miss"] = len(miss)
    out["worker_pid"] = w[0]["pid"]
    out["total"] = (t["t1"] - t["t0"]) / 1e6
    out["chain_sum"] = sum(out[name] for name, _, _ in chain)
    neg = [name for name, a, b in chain if b < a]
    if neg:
        return None, "negative " + ",".join(neg)
    return (runner, out), None


def pct(values, q):
    v = sorted(values)
    return v[min(len(v) - 1, int((len(v) - 1) * q))]


def analyze(result_file, timing_dir):
    data = json.load(open(result_file))
    marks = load_marks(timing_dir)
    rows, problems = [], {}
    j = 0
    for s in data["samples"]:
        if not s["warm"]:
            continue
        if not s["ok"]:
            problems["http_error"] = problems.get("http_error", 0) + 1
            continue
        while j < len(marks) and marks[j]["t"] < s["t0"]:
            j += 1
        k = j
        window = []
        while k < len(marks) and marks[k]["t"] <= s["t1"]:
            window.append(marks[k])
            k += 1
        res, err = split(s, window)
        if err:
            problems[err.split(" ")[0]] = problems.get(err.split(" ")[0], 0) + 1
            continue
        runner, out = res
        out["runner"] = runner
        out["path"] = s["path"]
        rows.append(out)
    http = sorted(s["ms"] for s in data["samples"] if s["warm"] and s["ok"])
    summary = {
        "file": result_file,
        "http": {"n": len(http), "p50": pct(http, .5), "p95": pct(http, .95), "min": http[0], "max": http[-1]},
        "joined": len(rows),
        "problems": problems,
        "runners": sorted({r["runner"] for r in rows}),
        "worker_pids": sorted({r["worker_pid"] for r in rows}),
        "load_miss_samples": sum(1 for r in rows if r["load_miss"]),
    }
    keys = [k for k in rows[0] if isinstance(rows[0][k], (int, float)) and k not in ("worker_pid",)] if rows else []
    summary["median_ms"] = {k: statistics.median([r[k] for r in rows if r[k] is not None]) for k in keys}
    summary["p95_ms"] = {k: pct([r[k] for r in rows if r[k] is not None], .95) for k in keys}
    paths = sorted({r["path"] for r in rows})
    if len(paths) > 1:
        summary["by_path"] = {}
        for path in paths:
            sub = [r for r in rows if r["path"] == path]
            summary["by_path"][path] = {
                "n": len(sub),
                "load_miss": sum(1 for r in sub if r["load_miss"]),
                "worker_pids": sorted({r["worker_pid"] for r in sub}),
                "median_ms": {k: statistics.median([r[k] for r in sub if r[k] is not None]) for k in keys},
            }
    return summary, rows


if __name__ == "__main__":
    summary, rows = analyze(sys.argv[1], sys.argv[2])
    if len(sys.argv) > 3:
        json.dump({"summary": summary, "rows": rows}, open(sys.argv[3], "w"))
    print(json.dumps(summary, indent=1))
