#!/usr/bin/env python3
"""Author a local DVD ISO from the project-generated DTS VOB."""
import json
import argparse
from pathlib import Path
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--output", type=Path, default=Path("work/dts-dvd"))
parser.add_argument("--channels", type=int, choices=(2, 6), default=2)
args = parser.parse_args()
root = args.output.resolve()
if root.exists():
    raise SystemExit(f"Output directory already exists: {root}")
root.mkdir(parents=True)
commands = []


def run(args):
    result = subprocess.run(args, capture_output=True, text=True, check=False)
    commands.append(dict(command=args, exit_code=result.returncode,
                         stdout=result.stdout, stderr=result.stderr))
    if result.returncode:
        raise RuntimeError(result.stderr)


versions = {}
for name, flag in [("ffmpeg", "-version"), ("dvdauthor", "--version"),
                   ("mkisofs", "--version")]:
    result = subprocess.run([name, flag], capture_output=True, text=True, check=False)
    versions[name] = (result.stdout + result.stderr).strip()

program = root / "program.mpg"
run(["ffmpeg", "-nostdin", "-y", "-v", "error",
     "-f", "lavfi", "-i", "testsrc2=size=352x240:rate=30000/1001:duration=2",
     "-f", "lavfi", "-i", "sine=frequency=440:duration=2:sample_rate=48000",
     "-map", "0:v", "-map", "1:a", "-target", "ntsc-dvd", "-s", "352x240",
     "-aspect", "4:3", "-g", "15", "-bf", "0", "-flags", "+cgop",
     "-sc_threshold", "1000000000", "-b:v", "1000k", "-c:a", "dca",
     "-strict", "experimental", "-b:a", "768k", "-ac", str(args.channels), "-ar", "48000",
     "-f", "dvd", str(program)])
xml = root / "author.xml"
xml.write_text(
    f'<dvdauthor dest="{root / "dvd"}"><vmgm /><titleset><titles>'
    '<video format="ntsc" aspect="4:3" />'
    f'<audio format="dts" channels="{args.channels}" lang="en" />'
    f'<pgc><vob file="{program}" /><post>exit;</post></pgc>'
    '</titles></titleset></dvdauthor>\n'
)
run(["env", "VIDEO_FORMAT=NTSC", "dvdauthor", "-x", str(xml)])
image = root / "dts.iso"
run(["mkisofs", "-dvd-video", "-udf", "-o", str(image), str(root / "dvd")])
(root / "manifest.json").write_text(json.dumps(dict(
    source="project-owned synthetic video and tone; filters are in commands",
    generator="tools/dts/generate-dvd.py",
    versions=versions,
    commands=commands,
), indent=2) + "\n")
print(image)
