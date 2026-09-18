#!/usr/bin/env python3
"""Generate project-owned AC-3 fixtures. FFmpeg is a binary-only oracle.

No production parser, tables, or algorithms are imported. Sources are synthetic
PCM. Commands, binary version, digests and outcomes go in the JSON manifest.
"""
import argparse
import array
import hashlib
import json
import math
from pathlib import Path
import struct
import subprocess
import tempfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(command):
    result = subprocess.run(command, check=True, capture_output=True)
    return result.stdout


def source(rate, channels, kind):
    samples = []
    seed = 123456789
    for n in range(6144):
        for ch in range(channels):
            seed = (1664525 * seed + 1013904223) & 0xffffffff
            noise = seed / 4294967296 * 2 - 1
            value = 0 if kind == 'silence' else (
                0.13 * math.sin(2*math.pi*(431+ch*173)*n/rate)
                + 0.06*math.sin(2*math.pi*(3211+ch*293)*n/rate)
                + (0.015*noise if kind == 'broadband' else 0))
            samples.append(value)
    return struct.pack('<'+'f'*len(samples), *samples)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, default=Path('testdata/ac3'))
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    version = run(['ffmpeg', '-version']).decode().splitlines()[0]
    entries = []
    cases = [
        ('mono48', 48000, 'mono', 1, 'tones', '192k', []),
        ('stereo48', 48000, 'stereo', 2, 'broadband', '192k', ['-channel_coupling','1']),
        ('stereo44', 44100, 'stereo', 2, 'tones', '192k', ['-channel_coupling','0']),
        ('surround51', 48000, '5.1', 6, 'broadband', '448k', ['-channel_coupling','1']),
        ('mono32', 32000, 'mono', 1, 'tones', '192k', []),
        ('silence', 48000, 'stereo', 2, 'silence', '192k', []),
    ]
    for name, rate, layout, channels, kind, bitrate, extra in cases:
        pcm = source(rate, channels, kind)
        with tempfile.TemporaryDirectory(prefix='dvd-p4-ac3-') as folder:
            folder = Path(folder)
            (folder/'source.f32').write_bytes(pcm)
            encode = ['ffmpeg','-nostdin','-v','error','-f','f32le','-ar',str(rate),'-ch_layout',layout,
                      '-i',str(folder/'source.f32'),'-c:a','ac3','-b:a',bitrate,*extra,'-f','ac3',str(folder/'stream.ac3')]
            run(encode)
            decode = ['ffmpeg','-nostdin','-v','error','-drc_scale','0','-i',str(folder/'stream.ac3'),
                      '-f','f32le','-c:a','pcm_f32le',str(folder/'reference.f32')]
            run(decode)
            stream = (folder/'stream.ac3').read_bytes()
            reference = (folder/'reference.f32').read_bytes()
            # Store native AC-3 order; FFmpeg emits WAV order for multichannel.
            if channels == 6:
                samples = struct.unpack('<'+'f'*(len(reference)//4), reference)
                native = [samples[i+j] for i in range(0,len(samples),6) for j in [0,2,1,4,5,3]]
                reference = struct.pack('<'+'f'*len(native), *native)
            (args.output/(name+'.ac3')).write_bytes(stream)
            (args.output/(name+'.f32')).write_bytes(reference)
            entries.append(dict(name=name, source='tool-generated from project synthetic PCM', sample_rate=rate,
                channels=channels, source_pcm_sha256=digest(pcm), input_sha256=digest(stream), reference_sha256=digest(reference),
                encode_command=[x.replace(str(folder),'$TMP') for x in encode], decode_command=[x.replace(str(folder),'$TMP') for x in decode],
                outcome='encoder and decoder exited 0', reference_order='native AC-3, LFE last'))
    (args.output/'manifest.json').write_text(json.dumps(dict(generator='tools/ac3/generate-fixtures.py', oracle=version, fixtures=entries),indent=2)+'\n')

if __name__ == '__main__':
    main()
