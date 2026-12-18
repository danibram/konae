"""Count local Wasm function calls inside one synthetic StarlingMonkey read."""
from pathlib import Path
import sys

from instrument import FIRST, IMPORTS, call, const, get, instrument, leb, put

BASE, CURSOR, END, VALUE = range(FIRST, FIRST + 4)
FUNCTIONS = 12701
SIZE = FUNCTIONS * 4


def increment(index):
    offset = leb(index * 4)
    code = get(BASE) + b"\x04\x40"
    code += get(BASE) + get(BASE) + b"\x28\x02" + offset
    return code + const(1) + b"\x6a\x36\x02" + offset + b"\x0b"


def start():
    code = const(0) * 2 + const(4) + const(SIZE) + call(4454) + put(BASE)
    return code + get(BASE) + const(0) + const(SIZE) + b"\xfc\x0b\x00"


def finish():
    # Encode the low 20 bits in place and stop counting before sending the suffix.
    code = get(BASE) + put(CURSOR) + get(BASE) + const(SIZE) + b"\x6a" + put(END)
    code += b"\x03\x40" + get(CURSOR) + b"\x28\x02\x00" + put(VALUE)
    for i in range(4):
        code += get(CURSOR) + get(VALUE) + const(15 - 5 * i)
        code += b"\x76" + const(31) + b"\x71" + const(65) + b"\x6a\x3a\x00" + leb(i)
    code += get(CURSOR) + const(4) + b"\x6a" + put(CURSOR)
    code += get(CURSOR) + get(END) + b"\x49\x0d\x00\x0b"
    return code + get(BASE) + const(0) + put(BASE) + const(SIZE) + call(24) + b"\x1a\x0b"


def counters(functions):
    if functions != FUNCTIONS:
        raise ValueError("Unexpected function count")
    return increment, {
        9256568: (const(0), start() + const(0)),
        9256607: (b"\x0b", finish()),
    }


def decode(path):
    trace, = [line.split(" ", 2)[2] for line in path.read_text().splitlines() if line.startswith("trace ")]
    digits = [ord(ch) - 65 for ch in trace]
    if len(digits) != SIZE or any(digits[:IMPORTS * 4]) or not all(0 <= d < 32 for d in digits):
        raise ValueError(f"Invalid counter data in {path}")
    for index, (a, b, c, d) in enumerate(zip(*[iter(digits)] * 4)):
        calls = a << 15 | b << 10 | c << 5 | d
        if calls:
            yield index, calls


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "instrument":
        result = instrument(Path(sys.argv[2]).read_bytes(), counters=counters, extra_globals=4)
        with Path(sys.argv[3]).open("xb") as target:
            target.write(result)
    elif len(sys.argv) == 3 and sys.argv[1] == "decode":
        rows = list(decode(Path(sys.argv[2])))
        print("index\tcalls")
        for index, calls in rows:
            print(index, calls, sep="\t")
    else:
        sys.exit("Usage: entries.py instrument INPUT OUTPUT | entries.py decode TRACE")
