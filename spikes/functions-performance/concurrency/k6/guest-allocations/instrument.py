"""Instrument the pinned StarlingMonkey core for one synthetic read with one chunk."""
from hashlib import sha256
from pathlib import Path
import sys

from counts import SITES

CODE_SHA = "9ba6eab0fb8f37a5a860fece1749f4a64a4d1bdbdef78acbdf786937a54d70b0"
FIRST = 5
IMPORTS = 34
BUFFER = FIRST + len(SITES)


def leb(n, signed=False):
    if n < (64 if signed else 128):
        return bytes([n])
    return bytes([128 | (n & 127)]) + leb(n >> 7, signed)


def block(data):
    return leb(len(data)) + data


def read(data, at):
    value = 0
    for shift in range(0, 35, 7):
        byte = data[at]
        at += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, at
    raise ValueError("Invalid u32")


def sections(data):
    pos = 8
    while pos < len(data):
        size, start = read(data, pos + 1)
        end = start + size
        if end > len(data):
            raise ValueError("Truncated section")
        yield data[pos], pos, start, end
        pos = end


def get(i):
    return b"\x23" + leb(i)


def put(i):
    return b"\x24" + leb(i)


def const(i):
    return b"\x41" + leb(i, signed=True)


def call(i):
    return b"\x10" + leb(i)


def snapshot(slot):
    dest = BUFFER + 1 + slot * len(SITES)
    return b"".join(get(FIRST + i) + put(dest + i) for i in range(len(SITES)))


def emit():
    # Save the final values before allocating the suffix or calling the host again.
    size = 12 * len(SITES)
    code = snapshot(2) + const(0) * 2 + const(4) + const(size) + call(4454) + put(BUFFER)
    for i in range(3 * len(SITES)):
        for j in range(4):
            code += get(BUFFER) + get(BUFFER + 1 + i) + const(15 - 5 * j)
            code += b"\x76" + const(31) + b"\x71" + const(65) + b"\x6a"
            code += b"\x3a\x00" + leb(4 * i + j)
    return code + get(BUFFER) + const(size) + call(24) + b"\x1a\x0b"


def site_counters(functions):
    def entry(index):
        if index in SITES:
            g = FIRST + list(SITES).index(index)
            return get(g) + const(1) + b"\x6a" + put(g)

    return entry, {
        9255650: (call(18), snapshot(0) + call(18)),
        9255928: (call(24), snapshot(1) + call(24)),
        9256607: (b"\x0b", emit()),
    }


def instrument_code(core, start, end, counters=site_counters):
    if sha256(core[start:end]).hexdigest() != CODE_SHA:
        raise ValueError("Unexpected engine code")
    count, pos = read(core, start)
    entry, patches = counters(IMPORTS + count)
    result = [leb(count)]
    for index in range(IMPORTS, IMPORTS + count):
        size, begin = read(core, pos)
        pos = begin + size
        body = core[begin:pos]
        if increment := entry(index):
            groups, at = read(core, begin)
            for _ in range(groups):
                _, at = read(core, at)
                at += 1
            if at not in patches:
                patches[at] = b"", increment
        for offset in sorted([p for p in patches if begin <= p < pos], reverse=True):
            old, new = patches.pop(offset)
            p = offset - begin
            if body[p:p + len(old)] != old:
                raise ValueError(f"Unexpected instruction at {offset}")
            body = body[:p] + new + body[p + len(old):]
        result.append(block(body))
    if patches or pos != end:
        raise ValueError("Incomplete instrumentation")
    return b"".join(result)


def instrument(component, *, counters=site_counters, extra_globals=4 * len(SITES) + 1):
    pos, start, end = [(p, a, b) for kind, p, a, b in sections(component)
                       if kind == 1 and b - a > 1_000_000][0]
    core = component[start:end]
    out = [core[:8]]
    changed = []
    for kind, p, a, b in sections(core):
        if kind == 6:
            count, offset = read(core, a)
            if count != FIRST:
                raise ValueError("Unexpected global count")
            globals_ = leb(count + extra_globals) + core[offset:b] + b"\x7f\x01\x41\x00\x0b" * extra_globals
            out.append(b"\x06" + block(globals_))
        elif kind == 10:
            out.append(b"\x0a" + block(instrument_code(core, a, b, counters)))
        else:
            out.append(core[p:b])
            continue
        changed.append(kind)
    if changed != [6, 10]:
        raise ValueError("Missing or repeated sections")
    return component[:pos + 1] + block(b"".join(out)) + component[end:]


if __name__ == "__main__":
    with Path(sys.argv[2]).open("xb") as target:
        target.write(instrument(Path(sys.argv[1]).read_bytes()))
