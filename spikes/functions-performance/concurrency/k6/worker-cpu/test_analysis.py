import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from analysis import lookup, ranges, summarize_memory


class WasmSamples(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_padding_and_function_boundaries(self):
        path = self.root / 'symbols'
        path.write_text(
            '1: 00000000000000a0 0x10 FUNC LOCAL DEFAULT 3 wasm[0]::function[1]\n'
            '2: 00000000000000c0 12 FUNC LOCAL DEFAULT 3 wasm[0]::function[2]\n'
        )
        symbols = ranges(path)
        self.assertEqual(lookup(symbols, 0x9f), 'padding')
        self.assertEqual(lookup(symbols, 0xa0), 'wasm[0]::function[1]')
        self.assertEqual(lookup(symbols, 0xaf), 'wasm[0]::function[1]')
        self.assertEqual(lookup(symbols, 0xb0), 'padding')
        self.assertEqual(lookup(symbols, 0xcb), 'wasm[0]::function[2]')
        self.assertEqual(lookup(symbols, 0xcc), 'padding')

    def test_overlapping_symbols(self):
        path = self.root / 'symbols'
        path.write_text('1: 00 8 FUNC LOCAL DEFAULT 3 first\n2: 04 8 FUNC LOCAL DEFAULT 3 second\n')
        with self.assertRaises(ValueError):
            ranges(path)

    def test_counters_and_units(self):
        base = str(self.root / 'a')
        record = [[10000] * 9, [], [8000, 1000, 6000, 0, 0, 8192, 4096, 4096, 1000, 3000, 0, 0]]
        Path(base + '.Memory').write_text(json.dumps(record) + '\n')
        result = []
        summarize_memory(base, 'Memory', result, 1)
        measurements = {r['phase']: (r['unit'], r['avg']) for r in result}
        self.assertEqual(measurements['copied'], ('bytes', 4096))
        self.assertEqual(measurements['regions'], ('count', 3))
        self.assertEqual(measurements['restore'], ('us', 6))
        self.assertEqual(measurements['drop'], ('us', 10))
