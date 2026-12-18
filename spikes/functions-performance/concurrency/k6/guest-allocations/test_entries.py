import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

import counts
import entries
import instrument


TRACES = Path(__file__).with_name("traces")


class EntryTests(unittest.TestCase):
    def test_synthetic_read_matches_the_independent_phase_counters(self):
        calls = dict(entries.decode(TRACES / "entries.trace"))
        self.assertEqual(len(calls), 437)
        self.assertEqual(sum(calls.values()), 7441)
        for _, index, name, *_, total in counts.decode(TRACES / "cmpFinal.txt"):
            self.assertEqual(calls.get(index, 0), total, name)

    def test_rejects_bad_suffixes(self):
        with TemporaryDirectory() as folder:
            trace = Path(folder) / "trace"
            empty = "A" * entries.SIZE
            for suffix in (empty[:-1], empty[1:] + "a", "B" + empty[1:]):
                trace.write_text("trace all " + suffix)
                with self.assertRaises(ValueError):
                    list(entries.decode(trace))

    def test_refuses_a_different_engine_before_patching(self):
        with self.assertRaisesRegex(ValueError, "Unexpected engine code"):
            instrument.instrument_code(b"other", 0, 5, entries.counters)
