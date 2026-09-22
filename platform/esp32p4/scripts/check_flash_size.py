#!/usr/bin/env python3
"""Check the factory app entry before the flash command writes the board."""

import pathlib
import struct
import sys


def check(partition_table, application):
    # ESP-IDF v5.5.3 partition table format: 32-byte entries. The factory
    # app has type 0 and subtype 0. flash.sh writes it at offset 0x10000.
    table = pathlib.Path(partition_table).read_bytes()
    factories = []
    for offset in range(0, len(table) - 31, 32):
        magic, kind, subtype, address, size = struct.unpack_from("<HBBII", table, offset)
        if magic != 0x50AA:
            break
        if kind == 0 and subtype == 0:
            factories.append((address, size))
    if len(factories) != 1 or factories[0][0] != 0x10000:
        raise ValueError("expected one factory app partition at 0x10000")
    capacity = factories[0][1]
    length = pathlib.Path(application).stat().st_size
    if length > capacity:
        raise ValueError(f"app size {length} exceeds factory partition size {capacity}")
    print(f"App size {length} fits factory partition size {capacity}")


if __name__ == "__main__":
    try:
        check(*sys.argv[1:])
    except (OSError, ValueError, TypeError) as error:
        sys.exit(f"Flash size check failed: {error}")
