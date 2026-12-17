"""Match sampled Wasm offsets to the symbol table of each compiled image."""
import bisect
import json
from collections import Counter
from pathlib import Path
from statistics import mean, median

PHASES = 'setup instantiate input pre action post finish output drop'.split()
MEMORY = 'linear scan restore tableScan tableClear accessible resident copied scans regions tableScans tableRegions'.split()


def units(name):
    if name in ('accessible', 'resident', 'copied'):
        return 'bytes'
    if name in ('scans', 'regions', 'tableScans', 'tableRegions'):
        return 'count'
    return 'us'


def ranges(path):
    intervals = []
    for line in path.read_text().splitlines():
        p = line.split()
        if len(p) < 8 or p[3] != 'FUNC' or p[6] != '3':
            continue
        lo, size = int(p[1], 16), int(p[2], 0)
        if size:
            intervals.append((lo, lo + size, p[7]))
    intervals.sort()
    if not intervals or any(a[1] > b[0] for a, b in zip(intervals, intervals[1:])):
        raise ValueError(f'Invalid symbol ranges in {path}')
    return intervals


def lookup(intervals, pc):
    i = bisect.bisect_right(intervals, (pc, float('inf'))) - 1
    if i < 0 or pc >= intervals[i][1]:
        return 'padding'
    return intervals[i][2]


def records(path):
    with path.open() as stream:
        return [json.loads(line) for line in stream if line.startswith('[')]


def isolated(name, stages, samples):
    intervals = ranges(Path(name + '.symbols'))
    hits = Counter()
    collected = records(Path(name + '.Probe'))
    assert len(collected) == 9600
    for times, pcs in collected:
        assert len(times) == len(PHASES)
        hits.update(lookup(intervals, pc) for pc in pcs)
    assert hits.total() > 0
    for func, count in hits.most_common():
        samples.append(dict(variant=name, symbol=func, samples=count, total=hits.total(),
                            percent=round(100 * count / hits.total(), 3)))
    summarize_memory(name, 'Memory', stages, 9600)


def summarize_memory(name, kind, stages, expected):
    rows = []
    for times, pcs, counters in records(Path(name + '.' + kind)):
        assert not pcs and len(times) == len(PHASES) and len(counters) == len(MEMORY)
        assert all(v >= 0 for v in times + counters)
        assert counters[0] <= times[-1] and counters[1] + counters[2] <= counters[0]
        rows.append(times + counters)
    assert len(rows) == expected
    for phase, values in zip(PHASES + MEMORY, zip(*rows, strict=True), strict=True):
        scale = 1 if units(phase) == 'bytes' else 1000
        stages.append(dict(variant=name, phase=phase, samples=len(values), unit=units(phase),
                           avg=round(mean(values) / scale, 3), med=round(median(values) / scale, 3)))


def reports(out, write):
    stages, samples, http = [], [], []
    for name in ('cmpBase', 'cmpHot', 'cmpPrior'):
        if Path(name + '.Probe').exists():
            isolated(name, stages, samples)
    if stages:
        write('isolated.tsv', stages)
        write('symbols.tsv', samples)
    wide = []
    for name in ('cmpBase', 'cmpBase2', 'cmpBase3', 'cmpEight', 'cmpHot'):
        if Path(name + '.Wide').exists():
            summarize_memory(name, 'Wide', wide, 2000)
    if wide:
        write('wide.tsv', wide)
    profile = out / 'profile'
    if (profile / 'runs.json').exists():
        for label in json.loads((profile / 'runs.json').read_text()):
            metrics = json.loads((profile / (label + '.json')).read_text())
            n = metrics['valid']['values']['count']
            assert n > 0 and metrics['worker_samples']['values']['count'] == n
            for key in PHASES + MEMORY:
                row = metrics['worker_' + key]['values']
                http.append(dict(variant=label, phase=key, samples=n, unit=units(key),
                                 avg=round(row['avg'], 3), med=round(row['med'], 3),
                                 p95=round(row['p(95)'], 3)))
        write('phases.tsv', http)


def main():
    import csv

    out = Path('out')
    out.mkdir(exist_ok=True)

    def write(name, rows):
        with (out / name).open('w', newline='') as stream:
            writer = csv.DictWriter(stream, list(rows[0]), delimiter='\t', lineterminator='\n')
            writer.writeheader()
            writer.writerows(rows)

    if not any(Path('.').glob('*.Probe')) and not (out / 'profile/runs.json').exists():
        raise SystemExit('Run from the directory containing the extracted worker measurements.')
    reports(out, write)


if __name__ == '__main__':
    main()
