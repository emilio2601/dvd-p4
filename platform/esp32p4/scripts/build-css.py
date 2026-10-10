#!/usr/bin/env python3
"""Build firmware with private CSS credentials; never print key values."""
import argparse
import os
from pathlib import Path
import subprocess


def player_key(path, index):
    data = path.expanduser().read_bytes()
    if len(data) > 65536:
        raise ValueError('key file exceeds 65536 bytes')
    entries = data.decode('ascii').splitlines()
    keys = []
    for entry in entries:
        value = ''.join(entry.split())
        if not value:
            continue
        if len(value) != 10 or any(c not in '0123456789abcdefABCDEF' for c in value):
            raise ValueError('key file must contain five hexadecimal bytes per nonempty line')
        keys.append(value)
    if index < 0 or index >= len(keys):
        raise ValueError('player index is outside the key file')
    return keys[index]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--player-key-file', required=True, type=Path)
    parser.add_argument('--player-index', type=int, default=0)
    parser.add_argument('cargo_args', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    try:
        key = player_key(args.player_key_file, args.player_index)
    except (OSError, UnicodeError, ValueError) as error:
        parser.exit(2, f'CSS key file: {error}\n')
    cargo_args = args.cargo_args
    if cargo_args[:1] == ['--']:
        cargo_args = cargo_args[1:]
    if not cargo_args:
        cargo_args = ['--release', '--locked', '--features', 'playback-proxy']
    environment = dict(os.environ)
    environment['DVD_P4_CSS_PLAYER_KEY'] = key
    return subprocess.call(['cargo', 'build', *cargo_args],
                           cwd=Path(__file__).resolve().parents[1], env=environment)


if __name__ == '__main__':
    raise SystemExit(main())
