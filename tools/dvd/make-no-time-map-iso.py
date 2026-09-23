#!/usr/bin/env python3
"""Derive a DVD-Video ISO without VTS time maps from a generated ISO.

Input must be a self-authored ISO. The script changes only the VTS_TMAPTI
sector pointer in each VTS IFO and its BUP copy, unless --one-chapter is set.
That option also exposes one title chapter and one PGC program while retaining
all cells and VOB data. DVD-Video field syntax:
SourceForge DVD-Video Information, VTS IFO tables, VTS_TMAPTI (accessed
2026-09-23), IFO header, TT_SRPT, and PGC fields. The DVD Forum Video
Specifications, version 1.14, are unavailable.
"""

import argparse
from pathlib import Path
import re
import subprocess

SECTOR_BYTES = 2048
TIME_MAP_POINTER = 0xD4
ENTRY = re.compile(
    r"\[\s*(\d+)\s+\d+\]\s+((?:VTS_\d\d_0|VIDEO_TS)\.(?:IFO|BUP);1)\s*$"
)


def dvd_files(iso: Path) -> dict[str, int]:
    listing = subprocess.run(
        ["isoinfo", "-i", str(iso), "-l"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    result = {}
    in_video_ts = False
    for line in listing.splitlines():
        if line.startswith("Directory listing of "):
            in_video_ts = line == "Directory listing of /VIDEO_TS/"
        match = ENTRY.search(line) if in_video_ts else None
        if match:
            lba, name = match.groups()
            if name in result:
                raise ValueError(f"duplicate file: {name}")
            result[name] = int(lba)
    if not result:
        raise ValueError("ISO has no DVD IFO and BUP files")
    return result


def pointer_at(image, lba: int) -> int:
    image.seek(lba * SECTOR_BYTES)
    if image.read(12) != b"DVDVIDEO-VTS":
        raise ValueError(f"VTS signature is absent at LBA {lba}")
    image.seek(lba * SECTOR_BYTES + TIME_MAP_POINTER)
    return int.from_bytes(image.read(4), "big")


def read_file(image, lba: int, length: int = 128 * 1024) -> bytes:
    image.seek(lba * SECTOR_BYTES)
    return image.read(length)


def word(data: bytes, offset: int) -> int:
    return int.from_bytes(data[offset : offset + 2], "big")


def dword(data: bytes, offset: int) -> int:
    return int.from_bytes(data[offset : offset + 4], "big")


def one_chapter_offsets(image, entries: dict[str, int]) -> dict[str, list[tuple[int, bytes]]]:
    if set(entries) != {
        "VIDEO_TS.IFO;1", "VIDEO_TS.BUP;1", "VTS_01_0.IFO;1", "VTS_01_0.BUP;1"
    }:
        raise ValueError("--one-chapter requires one VTS with IFO/BUP pairs")
    changes = {}
    for name, lba in entries.items():
        data = read_file(image, lba)
        if name.startswith("VIDEO_TS"):
            if data[:12] != b"DVDVIDEO-VMG":
                raise ValueError(f"invalid VMG signature: {name}")
            table = dword(data, 0xC4) * SECTOR_BYTES
            if word(data, table) != 1 or word(data, table + 10) < 2:
                raise ValueError(f"expected one long title: {name}")
            changes[name] = [(table + 10, b"\0\1")]
        else:
            if data[:12] != b"DVDVIDEO-VTS":
                raise ValueError(f"invalid VTS signature: {name}")
            ptt = dword(data, 0xC8) * SECTOR_BYTES
            pgci = dword(data, 0xCC) * SECTOR_BYTES
            pgc = pgci + dword(data, pgci + 12)
            if (word(data, ptt) != 1 or dword(data, ptt + 8) != 12
                    or dword(data, ptt + 4) < 16 or word(data, pgci) != 1
                    or data[pgc + 2] < 2 or data[pgc + 3] < 2):
                raise ValueError(f"expected one long PGC: {name}")
            changes[name] = [(ptt + 4, (15).to_bytes(4, "big")), (pgc + 2, b"\1")]
    return changes


def verify_only_metadata_changed(
    source: Path,
    output: Path,
    pointers: dict[str, tuple[int, int]],
    entries: dict[str, int],
    chapter_changes: dict[str, list[tuple[int, bytes]]],
) -> int:
    if source.stat().st_size != output.stat().st_size:
        raise ValueError("ISO size changed")
    allowed = set()
    for lba, pointer in pointers.values():
        if pointer:
            allowed.update(range(lba * SECTOR_BYTES + TIME_MAP_POINTER,
                                 lba * SECTOR_BYTES + TIME_MAP_POINTER + 4))
    for name, changes in chapter_changes.items():
        for offset, value in changes:
            start = entries[name] * SECTOR_BYTES + offset
            allowed.update(range(start, start + len(value)))
    changed = set()
    with source.open("rb") as original, output.open("rb") as derived:
        base = 0
        while chunk := original.read(4 * 1024 * 1024):
            comparison = derived.read(len(chunk))
            if chunk != comparison:
                changed.update(base + i for i, (a, b) in
                               enumerate(zip(chunk, comparison)) if a != b)
                if not changed <= allowed:
                    raise ValueError("media or unrelated ISO bytes changed")
            base += len(chunk)
    if not changed:
        raise ValueError("output has no changes")
    return len(changed)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="self-authored input ISO")
    parser.add_argument("output", type=Path, help="new output ISO")
    parser.add_argument(
        "--one-chapter", action="store_true",
        help="expose one chapter and one PGC program, keeping all cells",
    )
    args = parser.parse_args()
    source = args.source.resolve()
    output = args.output.resolve()
    if source == output or output.exists():
        raise ValueError("output must be a new file and differ from source")
    entries = dvd_files(source)
    vts_entries = {name: lba for name, lba in entries.items() if name.startswith("VTS_")}
    pairs = {}
    with source.open("rb") as image:
        for name, lba in vts_entries.items():
            pairs[name] = (lba, pointer_at(image, lba))
        chapter_changes = one_chapter_offsets(image, entries) if args.one_chapter else {}
    for name in list(pairs):
        if name.endswith(".IFO;1"):
            backup = name.replace(".IFO;1", ".BUP;1")
            if backup not in pairs:
                raise ValueError(f"backup is absent: {backup}")
            if pairs[name][1] != pairs[backup][1]:
                raise ValueError(f"IFO and backup differ: {name}")
    if not any(pointer for _, pointer in pairs.values()):
        raise ValueError("source has no populated time-map pointer")

    output.parent.mkdir(parents=True, exist_ok=True)
    # APFS clone keeps the 3.8 GB source fixture unchanged and avoids a second
    # physical copy before the metadata edit.
    subprocess.run(["cp", "-c", str(source), str(output)], check=True)
    try:
        with output.open("r+b") as image:
            for name, (lba, pointer) in sorted(pairs.items()):
                if pointer:
                    image.seek(lba * SECTOR_BYTES + TIME_MAP_POINTER)
                    image.write(b"\0\0\0\0")
                print(f"{name}: LBA {lba}, old time-map sector {pointer}")
            for name, changes in sorted(chapter_changes.items()):
                for offset, value in changes:
                    image.seek(entries[name] * SECTOR_BYTES + offset)
                    image.write(value)
                print(f"{name}: exposed one chapter across all cells")
            image.flush()
        with output.open("rb") as image:
            if any(pointer_at(image, lba) for lba, _ in pairs.values()):
                raise ValueError("output still has a time-map pointer")
        # Read the IFO through the image's file-system directory as well.
        for name in pairs:
            data = subprocess.run(
                ["isoinfo", "-i", str(output), "-x", f"/VIDEO_TS/{name}"],
                check=True,
                capture_output=True,
            ).stdout
            if int.from_bytes(data[TIME_MAP_POINTER : TIME_MAP_POINTER + 4], "big"):
                raise ValueError(f"file-system read still has a time map: {name}")
        for name, changes in chapter_changes.items():
            data = subprocess.run(
                ["isoinfo", "-i", str(output), "-x", f"/VIDEO_TS/{name}"],
                check=True, capture_output=True,
            ).stdout
            if any(data[offset : offset + len(value)] != value for offset, value in changes):
                raise ValueError(f"file-system read has old chapter metadata: {name}")
        changed = verify_only_metadata_changed(
            source, output, pairs, entries, chapter_changes
        )
    except BaseException:
        output.unlink(missing_ok=True)
        raise
    print(f"created {output}; changed {changed} metadata bytes")


if __name__ == "__main__":
    main()
