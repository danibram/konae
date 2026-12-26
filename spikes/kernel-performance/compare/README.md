# Compare Kernel performance

Run the manual **Kernel performance comparison** workflow with two trusted Git refs, or run the same comparison locally from the repository root. Use two commits that expose the same test helpers. The runner reads Git trees, so commit the code you want to measure first. It needs Git, tar, Python 3 and the Rust toolchain used by the Kernel.

```sh
python3 -B spikes/kernel-performance/compare/compare.py origin/main HEAD --out /tmp/kernel-ab
python3 -B spikes/kernel-performance/compare/compare.py origin/main origin/main --out /tmp/kernel-aa
```

Choose a new output directory each time. The second command runs the same executable twice per pair. Use it to see which warnings the machine produces on unchanged code. Run one comparison at a time on an idle machine. Avoid comparing results from different machines.

The workflow runs only on request. Timing warnings leave the command successful. Incorrect results, missing tests, incompatible fixtures or malformed samples fail the run. The report distinguishes a stale search result on the candidate from a fix for a stale baseline. Existing release and capacity checks keep their own budgets.

## What the comparison measures

The runner adds identical test code to temporary source copies and builds each with `cargo test --release --locked` in its own target directory. It checks that both revisions use the same SQLite benchmark and the same starter and file timing loops. Each process runs one named test in a fresh temporary directory.

| Area | Workload | What to check |
| --- | --- | --- |
| Action cache | Twelve small apps plus zero, one, three, four or five large apps. Four can alternate with small apps. A separate case repeats the small apps four times per round. | First round, warm round, small lookup p50 and p95, and how often the small apps receive a different program instance. The round includes observation overhead. |
| Direct upload | Zero, 10, 100, 1,000 or 10,000 live transfers with ten per app. Repeat with and without another open connection. SQLite uses WAL and full synchronization. | First cycle, admission alone and admission through confirmation. The cycle includes receipt creation and transfer removal. It excludes the payload, network and cleanup of the test receipt. |
| Search | Two actors search two or 500 rows on a restricted connection. They reuse one column or alternate between two. | Time for both queries, with assertions on returned row IDs. An independent check renames columns on an unrestricted connection and retries the lookup. |
| Existing benchmarks | Starter parsing and cache hits, cold and warm file index lookups, sequential SQLite reads and inserts, then 32 readers and one writer. | Compare each metric separately. The existing controls retain their original sample sizes and rounding. |

The new probes set aside five rounds and measure 60. The cache and upload cases also report the first round separately. Use these synthetic cases to investigate a change. They do not predict how often a given workload occurs in production.

## Reading the report

Open `report.md` and start with correctness. Each timing row has eight pairs by default. In four the base runs first, in four the candidate runs first. The runner alternates order after each pair. The two time columns show separate medians. The delta is the median of paired differences, so subtracting the columns can give another number. MAD is the median absolute deviation of those differences. Percentages use paired ratios and appear as `n/a` if any denominator was zero.

A pair counts toward a warning when the slowdown reaches both 10% and 1 µs. For p95 and p99 the thresholds are 20% and 2 µs. For a positive baseline below 1 µs, a doubling that adds at least 0.25 µs also qualifies. One more reload per round counts even when the baseline has none. These starting thresholds filter noise and have no statistical confidence guarantee.

- `review` means at least three out of four pairs crossed the thresholds **in each order** with the default settings.
- `variable` means at least half the pairs crossed, with weaker agreement in one or both orders.
- `lower` means the median paired change was negative. `below` covers the remaining cases.
- `--pairs 2` or `--pairs 4` runs a pilot without warnings. Longer comparisons require an even number of pairs and use the same 75% rule.

Keep `paired.json` for the tree IDs, executable and probe hashes, environment and per-process results. The `logs/` directory holds raw test output and `metrics.json` contains the report rows. Run the comparison tests with `python3 -B -m unittest discover -s spikes/kernel-performance/compare`.
