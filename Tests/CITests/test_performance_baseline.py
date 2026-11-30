from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
from performance_baseline import live_summary


def live_row(**changes):
    row = dict(error=None, text='你好。', capture_first_frame_ms=20,
               first_nonempty_partial_ms=100, open_ms=40, stop_to_final_ms=20,
               final_ms=200, peak_phys_footprint_bytes=400)
    return row | changes


class LiveBaselineTests(unittest.TestCase):
    def test_counts_missing_partial_failed_round_and_unstarted_round_separately(self):
        stats = live_summary([
            live_row(),
            live_row(first_nonempty_partial_ms=None, text='你', stop_to_final_ms=30),
            live_row(error='no speech', text=None, stop_to_final_ms=None,
                     final_ms=None, peak_phys_footprint_bytes=600),
        ], 4, '你好！')
        self.assertEqual((stats['successful'], stats['failed'], stats['unobserved']), (2, 1, 1))
        self.assertEqual(stats['first_nonempty_partial_ms'],
                         dict(n=1, p50=100, p95=100, failed=1, unobserved=2))
        self.assertEqual(stats['stop_to_final_ms'],
                         dict(n=2, p50=20, p95=30, failed=1, unobserved=1))
        self.assertEqual(stats['recognizer_open_share'], dict(n=2, p50=0.2, p95=0.2))
        self.assertEqual(stats['cer'], dict(edits=1, reference_characters=4, ratio=0.25))
        self.assertEqual(stats['peak_phys_footprint_bytes'], 600)

    def test_no_success_yields_no_latency_estimate_or_cer(self):
        stats = live_summary([live_row(error='open failed', final_ms=None, text=None)], 2, '你好')
        self.assertEqual(stats['open_ms'], dict(n=0, failed=1, unobserved=1))
        self.assertNotIn('cer', stats)
        self.assertNotIn('recognizer_open_share', stats)
