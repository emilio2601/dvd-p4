#!/usr/bin/env python3
"""Check chapter-page numbering in a completed nav_diagnose window log.

This checks disc metadata observations, not production playback support.
Sources: docs/DVD_NAVIGATION.md, "Button numbering diagnosis".
"""
import argparse
import re
from collections import Counter
from pathlib import Path


def check(text):
    lines = text.splitlines()
    end = re.fullmatch(r"menu NAV samples checked=(\d+); bounded windows only", lines[-1]) if lines else None
    if not end:
        raise ValueError("missing completed window scan")
    pages = {}
    case = None
    current = None
    for line in lines:
        if line.startswith("case "):
            case = line
            current = None
        elif line.startswith("VTS_"):
            header = re.search(r"status=(\d+) btn_sn=(\d+) btn_ns=(\d+) numeric_count=(\d+) groups=(\d+)", line)
            current = None
            if header and int(header[1]) == 1 and int(header[2]) and case not in pages:
                current = (tuple(map(int, header.groups()[1:])), {})
                pages[case] = current
        elif current and line.startswith("group="):
            row = re.fullmatch(r"group=(\d+) local=(\d+) numeric_candidate=.* rect=.* neighbours=(\[[\d, ]+\]) conditional=(\w+) action=(.*?) gprm_nonzero=(.*)", line)
            if not row:
                raise ValueError("invalid button observation")
            group, local = map(int, row.groups()[:2])
            key = (group, local)
            if key in current[1]:
                raise ValueError("duplicate button observation")
            current[1][key] = row.groups()[2:]
    if len(pages) != int(end[1]) or not pages:
        raise ValueError("a window has no new highlight page")
    counts = Counter()
    for (offset, count, numeric, groups), rows in pages.values():
        if count < 5 or numeric < 5 or not 1 <= groups <= 3 or len(rows) != count * groups:
            raise ValueError("incomplete chapter-page button table")
        for group in range(1, groups + 1):
            for local in range(1, count + 1):
                if rows.get((group, local)) != rows.get((1, local)):
                    raise ValueError("display groups disagree on button semantics")
            for local in range(1, 6):
                _, conditional, action, _ = rows[group, local]
                expected = f"Ok(Title {{ local: true, title: 1, chapter: {offset + local} }})"
                if conditional != "false" or action != expected:
                    raise ValueError("chapter target differs from offset plus local ID")
        counts[offset, numeric] += 1
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    if args.log.stat().st_size > 4 * 1024 * 1024:
        parser.error("log exceeds 4 MiB")
    counts = check(args.log.read_text())
    for (offset, numeric), cases in sorted(counts.items()):
        print(f"offset={offset} numeric_count={numeric} chapter_targets={offset + 1}..{offset + 5} cases={cases}")
    total = sum(counts.values())
    print(f"verified pages={total} chapter_buttons={total * 5}; display-group semantics agree")


if __name__ == "__main__":
    main()
