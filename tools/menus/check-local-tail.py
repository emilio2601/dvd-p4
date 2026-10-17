#!/usr/bin/env python3
"""Check local X11 playback with the generated long video tail disc.

Generate the input with generate.py --linear --video-seconds 20 --audio-seconds 0.25.
The player and xdotool are black boxes. The test stores logs, not decoded media.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import threading
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('iso', type=Path)
parser.add_argument('output', type=Path)
args = parser.parse_args()
args.output.mkdir(parents=True, exist_ok=True)
results = []


def key(pid, name):
    windows = subprocess.check_output(
        ['xdotool', 'search', '--onlyvisible', '--pid', str(pid), '--name', 'dvd-p4'],
        text=True, stderr=subprocess.PIPE, timeout=5).splitlines()
    subprocess.run(['xdotool', 'key', '--window', windows[0], name],
                   check=True, capture_output=True, timeout=5)


def run(name, direct=False, seek=False, pause=False):
    command = [str(args.binary.resolve()), 'play', str(args.iso.resolve()),
               '--title', '1', '--chapter', '1', '--stereo']
    if direct:
        command += ['--end-chapter', '1']
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               text=True, bufsize=1)
    lines = []
    first = threading.Event()
    ended = threading.Event()

    def read():
        with (args.output / (name + '.log')).open('w') as log:
            for line in process.stdout:
                log.write(line)
                log.flush()
                lines.append(line.rstrip())
                if 'first frame presented' in line:
                    first.set()
                if re.search(r'finished epoch=\d+ presented=', line):
                    ended.set()

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    began = time.monotonic()
    actions_done = False
    closing = False
    try:
        while process.poll() is None:
            elapsed = time.monotonic() - began
            if elapsed > 80:
                raise RuntimeError('playback did not finish within 80 seconds')
            if first.is_set() and not actions_done and elapsed >= 6:
                actions_done = True
                if pause:
                    key(process.pid, 'space')
                    time.sleep(2)
                    key(process.pid, 'space')
                if seek:
                    key(process.pid, 'l')
            if ended.is_set() and not closing:
                closing = True
                try:
                    key(process.pid, 'Escape')
                except (subprocess.CalledProcessError, IndexError):
                    # Navigation can close the window immediately after completion.
                    process.wait(timeout=5)
            time.sleep(0.1)
        reader.join(timeout=5)
        text = '\n'.join(lines)
        assert process.returncode == 0, text
        assert ended.is_set(), text
        assert 'video progress clock started' in text, text
        assert not re.search(r'error:|progress timeout|ClockRegressed', text), text
        match = re.search(r'finished epoch=(\d+) presented=(\d+) dropped=(\d+)', text)
        epoch, presented, dropped = map(int, match.groups())
        # Pi shader setup can drop the first one or two pictures. The tail
        # must introduce no further drops after the first progress report.
        assert dropped <= 2, text
        progress_drops = re.findall(r'progress epoch=' + str(epoch) + r' .*?dropped=(\d+)', text)
        assert progress_drops and all(int(value) == dropped for value in progress_drops), text
        assert 'late_frames: 0, silence_frames: 0, stalls: 0' in text, text
        if seek:
            assert epoch == 2 and presented > 30, text
            assert 'audio finished epoch=2 sample_frames=0' in text, text
        else:
            assert epoch == 1 and presented + dropped == 600, text
            assert 'audio finished epoch=1 sample_frames=12288' in text, text
        if pause:
            positions = re.findall(r'paused=(true|false) position_tick=Some\((\d+)\)', text)
            assert len(positions) >= 2 and positions[0][0] == 'true' and positions[1][0] == 'false', text
            assert positions[0][1] == positions[1][1], 'pause advanced presentation time'
        result = dict(name=name, command=command, exit_code=process.returncode,
                      wall_seconds=time.monotonic() - began, epoch=epoch,
                      presented=presented, dropped=dropped,
                      completion=next(line for line in lines if re.search(r'finished epoch=\d+ presented=', line)))
        results.append(result)
        (args.output / 'status.json').write_text(json.dumps(results, indent=2) + '\n')
        print(json.dumps(result), flush=True)
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


run('direct', direct=True)
run('navigation-pause', pause=True)
run('navigation-tail-seek', seek=True)
