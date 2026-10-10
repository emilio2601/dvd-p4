#!/usr/bin/env python3
"""Check bounded scan, restart, identity refusal, and decode on a self-authored ISO."""
import argparse
import importlib.util
import subprocess
import tempfile
from pathlib import Path

spec = importlib.util.spec_from_file_location("summary", Path(__file__).with_name("summarize-audit.py"))
summary = importlib.util.module_from_spec(spec)
spec.loader.exec_module(summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("fixture", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dvd-audit-check-") as folder:
        report = Path(folder) / "audit.tsv"
        base = [str(args.binary.resolve()), "audit-dvd", f"iso:{args.fixture.resolve()}", "--report", str(report)]

        def run(options, succeeds=True):
            result = subprocess.run(base + options, capture_output=True, text=True, timeout=180)
            if (result.returncode == 0) != succeeds:
                raise RuntimeError(f"unexpected result {result.returncode}: {result.stderr}")
            return result

        run(["--max-sectors", "100"])
        rows = summary.records(report.read_text())
        assert sum(row[3] for row in rows if row[0] == "coverage") == 100
        original = report.read_bytes()
        run(["--max-sectors", "100"], succeeds=False)
        assert report.read_bytes() == original
        # A different metadata identity must refuse append before writing rows.
        changed = original.decode().splitlines()
        identity = changed[0].split("\t")
        identity[2] = "deliberately-different"
        changed[0] = "\t".join(identity)
        report.write_text("\n".join(changed) + "\n")
        mismatch = report.read_bytes()
        result = run(["--resume"], succeeds=False)
        assert "identity differs" in result.stderr
        assert report.read_bytes() == mismatch
        report.write_bytes(original)
        run(["--resume", "--decode-frames", "30", "--decode-budget", "2000", "--seek-probes"])
        rows = summary.records(report.read_text())
        files = [row for row in rows if row[:3] == ("inventory", "disc", "vob_files")][-1]
        assert len({row[1] for row in rows if row[0] == "complete"}) == files[3]
        assert not any(row[0] in ("finding", "fatal") for row in rows)
        coverage = [row for row in rows if row[:3] == ("coverage", "decode", "cell_audio_jobs")]
        assert coverage and coverage[-1][3] > 0
        comparisons = [row for row in rows if row[0] == "seek"]
        assert comparisons and all(row[2] == "matched" for row in comparisons)
        before = len([row for row in rows if row[0] == "begin" and row[2] == "syntax_scan"])
        run(["--resume"])
        rows = summary.records(report.read_text())
        after = len([row for row in rows if row[0] == "begin" and row[2] == "syntax_scan"])
        assert before == after, "completed VOBs must not be scanned again"
    print("audit fixture: bounded read, restart, identity refusal, and decode passed")


if __name__ == "__main__":
    main()
