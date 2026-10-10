"""Synthetic report tests. These contain no media or production parser input."""
import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("summary", Path(__file__).with_name("summarize-audit.py"))
summary = importlib.util.module_from_spec(spec)
spec.loader.exec_module(summary)


class ReportTests(unittest.TestCase):
    def test_restart_replaces_partial_statistics_without_hiding_other_files(self):
        text = (
            "identity\tdisc\tabc\t1\tverified\n"
            "inventory\tdisc\tvob_files\t2\texpected_sectors=12\n"
            "begin\tA.VOB\tsyntax_scan\t1\tstart\n"
            "finding\tA.VOB\tpartial_header\t1\told attempt\n"
            "coverage\tA.VOB\tvob_sectors\t2\tpartial=true\n"
            "begin\tB.VOB\tsyntax_scan\t1\tstart\n"
            "coverage\tB.VOB\tvob_sectors\t4\tpartial=false\n"
            "complete\tB.VOB\tx\t4\tok\n"
            "begin\tA.VOB\tsyntax_scan\t1\trestart\n"
            "coverage\tA.VOB\tvob_sectors\t8\tpartial=false\n"
            "complete\tA.VOB\tx\t8\tok\n"
            "decode\tcell\tfailed\t2\tdecoder stopped\n"
        )
        result = summary.summarize(summary.records(text))
        self.assertNotIn("partial_header", result)
        self.assertIn("**2/2**", result)
        self.assertIn("**12**", result)
        self.assertIn("'failed': 1", result)
        self.assertIn("B.VOB", result)

    def test_nav_window_diagnosis_requires_complete_log(self):
        text = ("case scope=6 block=100\nstatus=0 btn_sn=0 result=Ok\n"
                "status=1 btn_sn=5 result=Err(Unsupported)\n"
                "case scope=6 block=200\nstatus=0 btn_sn=0 result=Ok\n"
                "menu NAV samples checked=2; bounded windows only\n")
        notes = summary.nav_notes(text)
        self.assertIn("**1/2 windows**", notes)
        self.assertIn("Observed values: 5", notes)
        with self.assertRaises(ValueError):
            summary.nav_notes(text.replace("menu NAV samples checked=2; bounded windows only\n", ""))

    def test_bad_or_truncated_report_is_rejected(self):
        for text in ["", "finding\tdisc\tx\t1\tbad\n", "identity\tdisc\tx\t1\tgood\ncoverage\ta"]:
            with self.assertRaises(ValueError):
                summary.records(text)


if __name__ == "__main__":
    unittest.main()
