#!/usr/bin/env python3
"""Read a bounded NAV window of up to 64 failed menu routes in an audit report."""
import argparse
import re
import subprocess
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="built nav_diagnose example")
    parser.add_argument("device", help="optical drive source")
    parser.add_argument("report", type=Path)
    parser.add_argument("--sectors", type=int, default=512, help="window length, 1..8192 (default 512)")
    args = parser.parse_args()
    if not 1 <= args.sectors <= 8192:
        parser.error("--sectors must be in 1..8192")
    cases = set()
    for line in args.report.read_text().splitlines():
        fields = line.split("\t")
        if len(fields) != 5 or fields[0] != "decode" or fields[2] != "failed":
            continue
        match = re.search(r"^Menu\((\d+)\).*sectors=(\d+)\.\.=(\d+)", fields[1])
        if not match:
            continue
        scope, block, last = map(int, match.groups())
        if not 1 <= scope <= 99 or not 0 <= block <= 0xffffffff:
            raise ValueError("invalid menu scope or sector")
        cases.add((scope, block, min(args.sectors, last - block + 1)))
    if len(cases) > 64:
        raise ValueError("more than 64 unique menu cases; select a smaller report")
    for scope, block, count in sorted(cases):
        print(f"case scope={scope} block={block}", flush=True)
        subprocess.run([str(args.binary.resolve()), args.device, f"VTS_{scope:02}_0.VOB", str(block), str(count)], check=True, timeout=120)
    print(f"menu NAV samples checked={len(cases)}; bounded windows only")


if __name__ == "__main__":
    main()
