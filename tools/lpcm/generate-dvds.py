#!/usr/bin/env python3
"""Make local DVD-Video LPCM fixtures with authoring tools as black boxes."""

import argparse
import json
from pathlib import Path
import subprocess
import struct


VARIANTS = (
    ("s16-48k-stereo", 48_000, 16, 2, "stereo"),
    ("s20-48k-stereo", 48_000, 20, 2, "stereo"),
    ("s24-48k-stereo", 48_000, 24, 2, "stereo"),
    ("s16-96k-stereo", 96_000, 16, 2, "stereo"),
    ("s20-96k-stereo", 96_000, 20, 2, "stereo"),
    ("s24-96k-stereo", 96_000, 24, 2, "stereo"),
    ("s16-48k-5.1", 48_000, 16, 6, "5.1"),
    ("s16-48k-7.1", 48_000, 16, 8, "7.1"),
)
DURATION_SECONDS = 6


def run(args, commands):
    result = subprocess.run(args, capture_output=True, text=True, check=False)
    commands.append({
        "command": args,
        "exit_code": result.returncode,
        "stdout": result.stdout,
        "stderr": result.stderr,
    })
    if result.returncode:
        raise RuntimeError(f"{args[0]} failed: {result.stderr}")
    return result


def pack_20_bit(source, channels):
    """Pack paired sample times as described by US 6,112,170 Fig. 1C."""
    group_bytes = 2 * channels * 4
    if len(source) % group_bytes:
        raise ValueError("20-bit source has a partial sample pair")
    packed = bytearray()
    for offset in range(0, len(source), group_bytes):
        samples = struct.unpack_from(f">{2 * channels}i", source, offset)
        for sample in samples:
            packed.extend(((sample >> 16) & 0xffff).to_bytes(2, "big"))
        for left, right in zip(samples[::2], samples[1::2]):
            packed.append(((left >> 12) & 0xf) << 4 | ((right >> 12) & 0xf))
    return packed


def check_20_bit_decode(vob, source, commands):
    command = [
        "ffmpeg", "-nostdin", "-v", "error", "-i", str(vob),
        "-map", "0:a:0", "-c:a", "pcm_s32be", "-f", "s32be", "pipe:1",
    ]
    result = subprocess.run(command, capture_output=True, check=False)
    commands.append({"command": command, "exit_code": result.returncode,
                     "stdout_bytes": len(result.stdout),
                     "stderr": result.stderr.decode(errors="replace")})
    if result.returncode or len(result.stdout) != len(source):
        raise RuntimeError("20-bit VOB decode did not preserve sample count")
    for original, decoded in zip(struct.iter_unpack(">i", source),
                                 struct.iter_unpack(">i", result.stdout)):
        if original[0] >> 12 != decoded[0] >> 12:
            raise RuntimeError("20-bit VOB decode differs from source")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    if root.exists():
        raise SystemExit(f"Output directory already exists: {root}")
    root.mkdir(parents=True)

    versions = {}
    for name, flag in (("ffmpeg", "-version"), ("ffprobe", "-version"),
                       ("dvdauthor", "--version"), ("mkisofs", "--version"),
                       ("mplex", "--help")):
        result = subprocess.run((name, flag), capture_output=True, text=True,
                                check=False)
        versions[name] = (result.stdout + result.stderr).splitlines()[0]

    manifest = {
        "source": "project-owned synthetic video and separate channel tones",
        "generator": "tools/lpcm/generate-dvds.py",
        "duration_seconds": DURATION_SECONDS,
        "versions": versions,
        "variants": [],
    }
    try:
        for name, rate, bits, channels, layout in VARIANTS:
            folder = root / name
            folder.mkdir()
            commands = []
            record = {
                "name": name,
                "sample_rate": rate,
                "bits_per_sample": bits,
                "channels": channels,
                "commands": commands,
            }
            manifest["variants"].append(record)
            tones = "|".join(
                f"0.07*sin(2*PI*{220 + 110 * channel}*t)"
                for channel in range(channels)
            )
            program = folder / "program.mpg"
            source_20 = None
            if bits == 20:
                video = folder / "video.m2v"
                run([
                    "ffmpeg", "-nostdin", "-y", "-v", "error",
                    "-f", "lavfi", "-i",
                    f"testsrc2=size=352x240:rate=30000/1001:duration={DURATION_SECONDS}",
                    "-an", "-c:v", "mpeg2video", "-pix_fmt", "yuv420p",
                    "-b:v", "1000k", "-maxrate", "1800k",
                    "-bufsize", "1835008", "-aspect", "4:3", "-g", "15",
                    "-bf", "0", "-flags", "+cgop",
                    "-sc_threshold", "1000000000", "-f", "mpeg2video",
                    str(video),
                ], commands)
                source_path = folder / "source.s32be"
                run([
                    "ffmpeg", "-nostdin", "-y", "-v", "error",
                    "-f", "lavfi", "-i",
                    f"aevalsrc={tones}:s={rate}:d={DURATION_SECONDS}:c={layout}",
                    "-c:a", "pcm_s32be", "-f", "s32be", str(source_path),
                ], commands)
                source_20 = source_path.read_bytes()
                audio = folder / "audio.lpcm"
                audio.write_bytes(pack_20_bit(source_20, channels))
                run([
                    "mplex", "-v", "0", "-f", "8", "-L",
                    f"{rate}:{channels}:20", "-o", str(program),
                    str(video), str(audio),
                ], commands)
            else:
                run([
                    "ffmpeg", "-nostdin", "-y", "-v", "error",
                    "-f", "lavfi", "-i",
                    f"testsrc2=size=352x240:rate=30000/1001:duration={DURATION_SECONDS}",
                    "-f", "lavfi", "-i",
                    f"aevalsrc={tones}:s={rate}:d={DURATION_SECONDS}:c={layout}",
                    "-map", "0:v", "-map", "1:a", "-target", "ntsc-dvd",
                    "-s", "352x240", "-aspect", "4:3", "-g", "15",
                    "-bf", "0", "-flags", "+cgop",
                    "-sc_threshold", "1000000000", "-b:v", "1000k",
                    "-c:a", "pcm_dvd", "-sample_fmt",
                    "s16" if bits == 16 else "s32", "-ar", str(rate),
                    "-ac", str(channels), "-f", "dvd", str(program),
                ], commands)
            probe = run([
                "ffprobe", "-v", "error", "-select_streams", "a:0",
                "-show_entries",
                "stream=codec_name,sample_rate,channels,bits_per_raw_sample",
                "-of", "json", str(program),
            ], commands)
            streams = json.loads(probe.stdout)["streams"]
            expected = {
                "codec_name": "pcm_dvd", "sample_rate": str(rate),
                "channels": channels, "bits_per_raw_sample": str(bits),
            }
            if len(streams) != 1 or any(
                streams[0].get(key) != value for key, value in expected.items()
            ):
                raise RuntimeError(f"{name}: unexpected PCM format: {streams}")
            xml = folder / "author.xml"
            xml.write_text(
                f'<dvdauthor dest="{folder / "dvd"}"><vmgm />'
                '<titleset><titles><video format="ntsc" aspect="4:3" />'
                f'<audio format="pcm" channels="{channels}" lang="en" />'
                f'<pgc><vob file="{program}" /><post>exit;</post></pgc>'
                '</titles></titleset></dvdauthor>\n'
            )
            run(["env", "VIDEO_FORMAT=NTSC", "dvdauthor", "-x", str(xml)],
                commands)
            ifo = (folder / "dvd" / "VIDEO_TS" / "VTS_01_0.IFO").read_bytes()
            format_byte = ((bits - 16) // 4) << 6
            format_byte |= (0x10 if rate == 96_000 else 0) | (channels - 1)
            if (ifo[0x202:0x204] != b"\0\1" or ifo[0x204] != 0x84
                    or ifo[0x205] != format_byte):
                raise RuntimeError(f"{name}: IFO audio attributes do not match")
            authored_vob = folder / "dvd" / "VIDEO_TS" / "VTS_01_1.VOB"
            authored_probe = run([
                "ffprobe", "-v", "error", "-select_streams", "a:0",
                "-show_entries",
                "stream=codec_name,sample_rate,channels,bits_per_raw_sample",
                "-of", "json", str(authored_vob),
            ], commands)
            authored_streams = json.loads(authored_probe.stdout)["streams"]
            if len(authored_streams) != 1 or any(
                authored_streams[0].get(key) != value
                for key, value in expected.items()
            ):
                raise RuntimeError(f"{name}: authored VOB PCM format differs")
            if source_20 is not None:
                check_20_bit_decode(authored_vob, source_20, commands)
            image = folder / f"{name}.iso"
            run(["mkisofs", "-dvd-video", "-udf", "-o", str(image),
                 str(folder / "dvd")], commands)
            if image.stat().st_size % 2048:
                raise RuntimeError(f"{name}: ISO size is not sector aligned")
            record["iso"] = str(image)
            record["iso_bytes"] = image.stat().st_size
            print(image, flush=True)
    finally:
        (root / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    main()
