"""Run the same manual release benchmarks on two Git trees."""

import argparse
import json
import os
import platform
import re
import subprocess
import tempfile
from pathlib import Path

from build import HERE, build, fingerprint, tree
from report import summarize, write_report

CACHE = {"small": 12, "one": 12, "fit": 12, "pressure": 12, "overflow": 12, "frequent": 48, "interleaved": 12}
TESTS = {
    **{case: "actions::program_cache::tests::profile_mixed_programs" for case in CACHE},
    "upload": "server::profile_direct_upload",
    "search": "actions::search::tests::profile_search",
    "starter": "actions::program_cache::tests::bench_starter_parse_and_cache_hit",
    "files": "files::index::tests::bench_file_index_lookup_at_capacity",
    "sqlite": "sqlite_bench::sqlite_bench",
}
CHECKS = {
    "rename": "actions::search::tests::verify_search_rename",
    "actor": "actions::search::tests::search_respects_the_actor_refreshes_the_index_and_rebuilds_after_reopen",
    "revision": "actions::program_cache::tests::reuses_only_the_exact_installation_app_revision_and_declaration",
    "receipts": "server::transfers::tests::direct_receipt_survives_a_legacy_transfer_and_is_scoped_to_its_owner",
    "quota": "server::transfers::tests::visitors_cannot_hold_the_transfers_signed_in_users_need",
}


def expected(test):
    if test in CACHE:
        return {
            f"cache/{test}/{name}": count
            for name, count in [
                ("first_ns", 1),
                ("round_ns", 60),
                ("small_ns", 60 * CACHE[test]),
                ("small_reloads", 60),
            ]
        }
    if test == "upload":
        return {
            f"upload/{n}/{mode}/{name}": count
            for n in (0, 10, 100, 1000, 10000)
            for mode in ("held", "closed")
            for name, count in [("first_ns", 1), ("admit_ns", 60), ("cycle_ns", 60)]
        }
    if test == "search":
        return {f"search/{n}/{mode}/pair_ns": 60 for n in (2, 500) for mode in ("same", "alternate")}
    raise ValueError(test)


def parse(test, log):
    if test == "starter":
        ((parse_ns, hit_ns),) = re.findall(r"parse=(\d+) ns/op, cached lookup=(\d+) ns/op", log)
        return {"starter/parse/mean": int(parse_ns), "starter/hit/mean": int(hit_ns)}
    if test == "files":
        ((cold, hot),) = re.findall(r"median lookup without index cache (\d+) us, with cache (\d+) us", log)
        return {"files/cold/p50": int(cold) * 1000, "files/hot/p50": int(hot) * 1000}
    if test == "sqlite":
        result = {}
        for label, count in [
            ("sequential read by id", 2000),
            ("sequential insert", 1000),
            ("concurrent list (32 readers)", 6400),
            ("concurrent insert (1 writer)", 300),
        ]:
            pattern = re.escape(label) + rf": n={count} p50=([\d.]+)ms p95=([\d.]+)ms p99=([\d.]+)ms"
            (values,) = re.findall(pattern, log)
            for p, ms in zip((50, 95, 99), values):
                result[f"sqlite/{label}/p{p}"] = round(float(ms) * 1_000_000)
        return result
    series = {}
    for raw in re.findall(r"KONAE_SAMPLE (.*)", log):
        case, metric, samples = json.loads(raw)
        key = case + "/" + metric
        if key in series or not isinstance(samples, list):
            raise ValueError(f"Malformed or duplicate metric {key}")
        series[key] = samples
    if {key: len(samples) for key, samples in series.items()} != expected(test):
        raise ValueError(f"Unexpected metrics or sample counts for {test}")
    return summarize(series)


def execute(work, side, case, path):
    with tempfile.TemporaryDirectory(dir=work) as scratch:
        env = {
            "PATH": os.environ["PATH"],
            "HOME": scratch,
            "TMPDIR": scratch,
            "RUST_MIN_STACK": "16777216",
            "CACHE_CASE": case,
        }
        flags = ["--ignored"] if case in TESTS or case == "rename" else []
        name = CHECKS[case] if case in CHECKS else TESTS[case]
        proc = subprocess.run(
            [work / f"{side}.bin", *flags, "--exact", name, "--nocapture", "--test-threads=1"],
            cwd=work / side / "kernel-rs/kernel",
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=180,
            check=False,
        )
    path.write_text(proc.stdout)
    if proc.returncode or "test result: ok. 1 passed; 0 failed;" not in proc.stdout:
        if case == "rename" and "stale body after column rename" in proc.stdout:
            return False
        raise RuntimeError(f"Test failed or did not run. See {path}")
    return True if case in CHECKS else parse(case, proc.stdout)


def measure(work, out, base, candidate, pairs):
    logs = out / "logs"
    logs.mkdir()
    data = {
        "base": base,
        "candidate": candidate,
        "host": platform.system() + " " + platform.machine(),
        "rustc": subprocess.check_output(["rustc", "-V"], text=True).strip(),
        "requested_pairs": pairs,
        "checks": {},
        "rounds": [],
        "probes": {p.name: fingerprint(p) for p in HERE.glob("*.rs")},
        "binaries": {side: fingerprint(work / f"{side}.bin") for side in ("base", "candidate")},
    }
    for side in ("base", "candidate"):
        for case in CHECKS:
            data["checks"][side + "/" + case] = execute(work, side, case, logs / f"{side}-{case}.log")
    for i in range(pairs):
        order = ["base", "candidate"] if i % 2 == 0 else ["candidate", "base"]
        row = {"order": "BA" if i % 2 else "AB", "base": {}, "candidate": {}}
        for case in TESTS:
            for side in order:
                path = logs / f"{i + 1}-{side}-{case}.log"
                row[side].update(execute(work, side, case, path))
        data["rounds"].append(row)
        (out / "paired.json").write_text(json.dumps(data, indent=2) + "\n")
        print(f"Pair {i + 1}/{pairs} complete", flush=True)
    return write_report(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("candidate")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--pairs", type=int, default=8)
    args = parser.parse_args()
    if args.pairs < 2 or args.pairs % 2:
        parser.error("--pairs must be even and at least 2")
    base, candidate = tree(args.base), tree(args.candidate)
    args.out.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp).resolve()
        build(work, base, "base")
        if base == candidate:
            (work / "candidate").symlink_to(work / "base", target_is_directory=True)
            (work / "candidate.bin").symlink_to(work / "base.bin")
        else:
            build(work, candidate, "candidate")
        if not measure(work, args.out.resolve(), base, candidate, args.pairs):
            raise SystemExit("Search returned stale rows. See report.md")


if __name__ == "__main__":
    main()
