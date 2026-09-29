#!/bin/sh
# Reproduce the project-owned DTS Core stream in testdata/dts.
# Requires FFmpeg 8.1.1 with the experimental dca encoder.
set -eu
cd "$(dirname "$0")/../.."
ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'sine=frequency=440:duration=0.25:sample_rate=48000' \
    -ac 2 -c:a dca -strict experimental -b:a 768k \
    -f dts -y testdata/dts/stereo48.dts
ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'sine=frequency=660:duration=0.25:sample_rate=48000' \
    -ac 6 -c:a dca -strict experimental -b:a 1536k \
    -f dts -y testdata/dts/surround51.dts
ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'color=c=black:s=720x480:r=30000/1001:d=0.25' \
    -i testdata/dts/stereo48.dts -map 0:v -map 1:a \
    -c:v mpeg2video -b:v 1000k -c:a copy \
    -f vob -y testdata/dts/stereo48.vob
