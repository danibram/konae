"""Decode the diagnostic response suffix. Each value carries the low 20 bits."""
import csv
from pathlib import Path
import sys

# Keep the six unclassified sites in the trace layout, outside the report.
SITES = {
    6216: "Interpret",
    6219: "NativeObject::create",
    6424: "QuoteJSONString",
    7306: "CreatePromiseObjectWithoutResolutionFunctions",
    7370: "EnqueuePromiseReactionJob",
    7380: "PerformPromiseThen",
    7382: "PerformPromiseThenWithReaction",
    7397: "AsyncFunctionAwait",
    7590: "NewObjectWithClassProto",
    7616: "PCToLineNumber",
    7761: "NativeGetProperty",
    7777: "NativeLookupOwnProperty<1>",
    7778: "NativeLookupOwnProperty<0>",
    7780: "NativeDefineProperty",
    8000: "SavedStacks::saveCurrentStack",
    8001: "SavedStacks::insertFrames",
    8127: "SharedShape::getInitialShape",
    8132: "SharedShape::getPropMapShape",
    8172: "NativeObject::addProperty",
    4859: None, 7700: None, 7564: None, 6418: None, 7259: None, 10735: None,
}


def decode(path):
    lines = path.read_text().splitlines()
    trace, = [line.split(" ", 2)[2] for line in lines if line.startswith("trace ")]
    digits = [ord(ch) - 65 for ch in trace]
    if len(digits) != 12 * len(SITES) or not all(0 <= d < 32 for d in digits):
        raise ValueError(f"Invalid counter data in {path}")
    values = [a << 15 | b << 10 | c << 5 | d for a, b, c, d in zip(*[iter(digits)] * 4)]
    for i, (site, name) in enumerate(SITES.items()):
        action, chunk, total = values[i::len(SITES)]
        if not action <= chunk <= total:
            raise ValueError(f"Counter decreased at {site} in {path}")
        if name:
            yield path.stem, site, name, action, chunk - action, total - chunk, total


if __name__ == "__main__":
    writer = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    writer.writerow(["variant", "index", "inferred_symbol", "to_action",
                     "to_chunk", "after_chunk", "total"])
    for filename in sorted(sys.argv[1:]):
        writer.writerows(decode(Path(filename)))
