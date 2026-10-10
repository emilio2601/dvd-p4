#!/usr/bin/env python3
"""Summarize metadata-only audit TSV. Discard replaced partial scan rows."""
import argparse
import collections
import html
import re
from pathlib import Path


def records(text):
    rows = []
    for number, line in enumerate(text.splitlines(), 1):
        fields = line.split("\t")
        if len(fields) != 5 or not fields[3].isdigit():
            raise ValueError(f"invalid TSV row {number}")
        rows.append((fields[0], fields[1], fields[2], int(fields[3]), fields[4]))
    if not rows or rows[0][:2] != ("identity", "disc"):
        raise ValueError("missing disc identity")
    starts = {row[1]: n for n, row in enumerate(rows) if row[0] == "begin"}
    return [row for n, row in enumerate(rows)
            if row[1] not in starts or n >= starts[row[1]]]


def quote(text):
    return html.escape(text, quote=False).replace("|", "\\|").replace("`", "'")


def summarize(rows):
    out = ["# DVD compatibility audit", "",
           "The report contains metadata and diagnostics. It contains no media or keys.", ""]
    coverage = [row for row in rows if row[0] == "coverage" and row[2] == "vob_sectors"]
    complete = {row[1] for row in rows if row[0] == "complete"}
    inventory = [row for row in rows if row[:3] == ("inventory", "disc", "vob_files")]
    out += [f"Completed VOB files: **{len(complete)}/{inventory[-1][3] if inventory else '?'}**.",
            f"Successfully read VOB sectors: **{sum(row[3] for row in coverage):,}**.", "",
            "| VOB | Sectors read | Coverage |", "| --- | ---: | --- |"]
    for _, scope, _, count, detail in coverage:
        out.append(f"| {quote(scope)} | {count:,} | {quote(detail)} |")
    findings = [row for row in rows if row[0] in ("finding", "fatal")]
    out += ["", "## Findings", "",
            "A parser rejection identifies input that this build could not accept. "
            "It does not establish that the disc is malformed. VM support probes are tentative.", "",
            "| Scope | Diagnostic | Count | Example locations |",
            "| --- | --- | ---: | --- |"]
    if not findings:
        out.append("| All tested scopes | No rejection reported | 0 | |")
    for _, scope, code, count, detail in findings:
        out.append(f"| {quote(scope)} | {quote(code)} | {count:,} | {quote(detail)} |")
    decode = [row for row in rows if row[0] == "decode"]
    states = collections.Counter(row[2] for row in decode)
    out += ["", "## Decode probes", "",
            f"Cell/audio probes across recorded runs: **{len(decode)}**. Outcomes: {dict(states)}.",
            f"Decoded pictures: **{sum(row[3] for row in decode):,}**."]
    for row in rows:
        if row[:3] == ("coverage", "decode", "cell_audio_jobs"):
            out.append(quote(row[4]))
    comparisons = [row for row in rows if row[0] == "seek"]
    out += ["", "## Seek comparisons", "", f"Near-start comparisons: **{len(comparisons)}**. Outcomes: {dict(collections.Counter(row[2] for row in comparisons))}.",
            f"Pictures compared with forward playback: **{sum(row[3] for row in comparisons):,}**."]
    for row in comparisons:
        out.append(f"- {quote(row[1])}: {row[2]}, {row[3]} pictures; {quote(row[4])}")
    out += ["", "## Limits", ""]
    for row in rows:
        if row[0] == "limit":
            out.append(f"- {quote(row[1])}: {quote(row[2])}: {quote(row[4])} (count={row[3]})")
    out += ["- Video and subtitle assemblers restart at each VOB file boundary.",
            "- The syntax scan does not decode all video slices, compressed audio frames, "
            "or subtitle pixels. Cell probes cover bounded prefixes.",
            "- Other angles, all interactive states, arbitrary seek positions, display timing, "
            "unallocated sectors, and P4 hardware are outside this coverage.", "",
            "## Feature inventory", "",
            "Counts below include metadata and syntax observations. They are not failures.", "",
            "| Feature | Count | Scopes |", "| --- | ---: | --- |"]
    features = collections.defaultdict(lambda: [0, set()])
    for kind, scope, code, count, _ in rows:
        if kind == "feature":
            features[code][0] += count
            features[code][1].add(scope)
    for code, (count, scopes) in sorted(features.items()):
        out.append(f"| {quote(code)} | {count:,} | {quote(', '.join(sorted(scopes)))} |")
    return "\n".join(out) + "\n"


def nav_notes(text):
    cases = text.split("case scope=")[1:]
    completed = re.search(r"menu NAV samples checked=(\d+);", text)
    if not completed or int(completed.group(1)) != len(cases):
        raise ValueError("incomplete NAV diagnosis log")
    values = set()
    rejected = 0
    for case in cases:
        numbers = [int(v) for v in re.findall(r"btn_sn=(\d+).*result=Err\(Unsupported\)", case)]
        nonzero = [value for value in numbers if value != 0]
        if nonzero:
            rejected += 1
            values.update(nonzero)
    return ("## Targeted NAV diagnosis\n\n"
            f"**{rejected}/{len(cases)} windows** contain NAV rejections with nonzero `btn_sn`. "
            f"Observed values: {', '.join(map(str, sorted(values)))}. "
            "The current highlight parser rejects this field when it is nonzero.\n\n"
            "The field is documented as the starting button number in the "
            "[DVDInfo PCI/HLI layout](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html). "
            "The next menu change must handle this metadata and test authored button selection and actions.\n\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--nav-samples", type=Path, help="completed check-nav-failures.py log")
    args = parser.parse_args()
    result = summarize(records(args.report.read_text()))
    if args.nav_samples:
        result = result.replace("## Findings", nav_notes(args.nav_samples.read_text()) + "## Findings", 1)
    args.output.write_text(result, encoding="utf-8")


if __name__ == "__main__":
    main()
