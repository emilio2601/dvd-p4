#!/usr/bin/env python3
"""Reproduce the independent DTS sample oracle with FFmpeg 9.0.2 binaries.

Run with --write to replace the asymmetric input and expected samples. Without
--write, regenerate both in memory and compare them with the checked-in files.
Only project-generated signals and streams are inputs. No codec source is used.
The output contains F32LE samples in stream order: stereo48, surround51,
asymmetric51. Select every 31st sample frame, starting at zero, in FFmpeg channel
order (L,R or L,R,C,LFE,SL,SR). The stride visits all 32 synthesis phases.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / "testdata/dts"


def ffmpeg(*args: str) -> bytes:
    return subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", *args],
        check=True, stdout=subprocess.PIPE,
    ).stdout


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    version = subprocess.check_output(["ffmpeg", "-version"], text=True).splitlines()[0]
    if not version.startswith("ffmpeg version 9.0.2 "):
        raise SystemExit(f"FFmpeg 9.0.2 is required; found {version}")
    with tempfile.TemporaryDirectory() as temporary:
        asymmetric = Path(temporary) / "asymmetric51.dts"
        ffmpeg(
            "-f", "lavfi", "-i",
            "aevalsrc=0.08*sin(2*PI*431*t)|0.06*sin(2*PI*719*t)|"
            "0.04*sin(2*PI*997*t)|0.09*sin(2*PI*61*t)|"
            "0.05*sin(2*PI*1237*t)|0.07*sin(2*PI*1597*t):s=48000:d=0.08:c=5.1",
            "-frames:a", "8", "-c:a", "dca", "-strict", "experimental",
            "-dca_adpcm", "true", "-b:a", "1536k", "-f", "dts", str(asymmetric),
        )
        expected = bytearray()
        for path, channels, samples in [
            (DATA / "stereo48.dts", 2, 12288),
            (DATA / "surround51.dts", 6, 12288),
            (asymmetric, 6, 4096),
        ]:
            pcm = ffmpeg("-f", "dts", "-i", str(path), "-c:a", "pcm_f32le", "-f", "f32le", "-")
            assert len(pcm) == samples * channels * 4, (path.name, len(pcm))
            for sample in range(0, samples, 31):
                expected.extend(pcm[sample * channels * 4:(sample + 1) * channels * 4])
        for name, contents in [("asymmetric51.dts", asymmetric.read_bytes()),
                               ("pcm-oracle.f32le", expected)]:
            path = DATA / name
            if args.write:
                path.write_bytes(contents)
            elif path.read_bytes() != contents:
                raise SystemExit(f"{path}: differs from FFmpeg 9.0.2 reproduction")
            print(f"{name}: {len(contents)} bytes {'written' if args.write else 'verified'}")


if __name__ == "__main__":
    main()
