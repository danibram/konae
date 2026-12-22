"""Keep tests with identical components in the same worker test process."""
import os
from pathlib import Path
import subprocess
import sys

os.chdir(Path(__file__).resolve().parents[1] / "kernel-rs/functions-runner-wasm")
binary = "target/release/deps/worker_isolation-tests"
flags = ["--test-threads=1"]
print("Wasm test flags", *flags, flush=True)
if sys.argv[1] == "0":
    units = sorted(Path("target/release/deps").glob("*-tests"))
    units.remove(Path(binary))
    if not units:
        sys.exit("Missing Wasm unit tests")
    for unit in units:
        subprocess.run([unit, *flags], check=True)
listing = subprocess.check_output([binary, "--list", "--format", "terse"], text=True)
names = [line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")]
shared = {
    "invoke_selects_the_named_bundle",
    "alternating_functions_stay_loaded_in_one_worker",
    "four_distinct_components_stay_loaded_in_one_worker",
    "six_distinct_components_share_one_worker",
}
if not shared <= set(names):
    sys.exit("Update the shared component group")
groups = [sorted(shared), [], []]
weights = [7, 0, 0]
for name in sorted(set(names) - shared):
    index = weights.index(min(weights))
    groups[index].append(name)
    weights[index] += 1
if sorted(sum(groups, [])) != sorted(names):
    sys.exit("Worker test partition differs from the executable")
selected = groups[int(sys.argv[1])]
result = subprocess.run([binary, *flags, "--exact", *selected], text=True, stdout=subprocess.PIPE)
print(result.stdout, end="")
result.check_returncode()
ran = [line.split()[1] for line in result.stdout.splitlines() if line.startswith("test ") and " ... " in line]
if sorted(ran) != sorted(selected):
    sys.exit("Worker shard ran an unexpected set of tests")
