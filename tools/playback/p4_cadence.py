#!/usr/bin/env python3
"""Measure P4 output cadence from UART decode-progress lines.

This measures elapsed time between 300-picture progress reports. It includes
input waits, command backpressure, and presentation pacing. It is not CPU
decode-work time or the headroom of an individual picture.
"""

import argparse
import re
from pathlib import Path


PROGRESS = re.compile(r"\bI \((\d+)\).*playback_proxy (?:decode_progress|decode) frames=(\d+)")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uart_log", type=Path)
    parser.add_argument("--fps", default="30000/1001", help="pictures/second (default: 30000/1001)")
    parser.add_argument("--from-frame", type=int, default=0)
    parser.add_argument("--to-frame", type=int)
    args = parser.parse_args()

    parts = args.fps.split("/")
    if len(parts) != 2:
        parser.error("--fps must be NUMERATOR/DENOMINATOR")
    try:
        numerator, denominator = (int(part) for part in parts)
    except ValueError:
        parser.error("--fps must be NUMERATOR/DENOMINATOR")
    if numerator <= 0 or denominator <= 0:
        parser.error("--fps must have positive numerator and denominator")

    previous = None
    margins = []
    print("end_frame elapsed_ms budget_ms cadence_margin_ms margin_ms_per_picture")
    for line in args.uart_log.read_text(errors="replace").splitlines():
        match = PROGRESS.search(line)
        if match is None:
            continue
        current = (int(match.group(2)), int(match.group(1)))
        if previous is not None:
            pictures = current[0] - previous[0]
            elapsed_ms = current[1] - previous[1]
            if pictures == 300 and elapsed_ms >= 0:
                if current[0] >= args.from_frame and (
                    args.to_frame is None or current[0] <= args.to_frame
                ):
                    budget_ms = pictures * denominator * 1000 / numerator
                    margin_ms = budget_ms - elapsed_ms
                    margins.append(margin_ms)
                    print(
                        f"{current[0]} {elapsed_ms} {budget_ms:.3f} "
                        f"{margin_ms:+.3f} {margin_ms / pictures:+.3f}"
                    )
        previous = current

    if margins:
        print(
            f"windows={len(margins)} min_margin_ms={min(margins):+.3f} "
            f"max_margin_ms={max(margins):+.3f} net_margin_ms={sum(margins):+.3f}"
        )
    else:
        parser.error("no contiguous 300-picture windows matched")


if __name__ == "__main__":
    main()
