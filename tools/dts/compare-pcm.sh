#!/bin/sh
# Compare project-generated Core PCM with an executable-only oracle.
# Requires FFmpeg 8.1.1, Python 3, and the local Rust toolchain.
set -eu
cd "$(dirname "$0")/../.."
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT HUP INT TERM

ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'sine=frequency=60:duration=0.25:sample_rate=48000' \
    -af 'pan=5.1|FL=0*c0|FR=0*c0|FC=0*c0|LFE=c0|BL=0*c0|BR=0*c0' \
    -c:a dca -strict experimental -b:a 1536k -f dts -y "$scratch/lfe.dts"
ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'sine=frequency=440:duration=0.25:sample_rate=48000' \
    -ac 2 -c:a dca -strict experimental -dca_adpcm true -b:a 768k \
    -f dts -y "$scratch/adpcm.dts"

compare() {
    label=$1
    input=$2
    channels=$3
    active_channel=$4
    expected_gain=$5
    cargo run --quiet --release --locked -p dvd-p4-dts --example decode_core -- "$input" \
        > "$scratch/ours.f64le"
    ffmpeg -hide_banner -loglevel error -f dts -i "$input" -ac "$channels" \
        -c:a pcm_f64le -f f64le -y "$scratch/oracle.f64le"
    python3 - "$label" "$scratch/ours.f64le" "$scratch/oracle.f64le" \
        "$channels" "$active_channel" "$expected_gain" <<'PY'
import array
import math
import pathlib
import sys

label, ours_path, oracle_path = sys.argv[1:4]
channels, active, expected = int(sys.argv[4]), int(sys.argv[5]), float(sys.argv[6])
ours = array.array("d")
oracle = array.array("d")
ours.frombytes(pathlib.Path(ours_path).read_bytes())
oracle.frombytes(pathlib.Path(oracle_path).read_bytes())
if sys.byteorder != "little":
    ours.byteswap()
    oracle.byteswap()
if len(ours) != len(oracle) or len(ours) % channels:
    raise SystemExit(f"{label}: PCM lengths differ")
x = ours[active::channels]
y = oracle[active::channels]
denominator = sum(v * v for v in x)
if denominator < 1e-6:
    raise SystemExit(f"{label}: selected channel is silent")
gain = sum(a * b for a, b in zip(x, y)) / denominator
residual = math.sqrt(sum((gain * a - b) ** 2 for a, b in zip(x, y)) / len(x))
print(f"{label}: {len(x)} samples, gain {gain:.9f}, residual {residual:.3g}")
if abs(gain - expected) > 0.002 or residual > 2e-6:
    raise SystemExit(f"{label}: waveform differs from oracle")
PY
}

compare stereo testdata/dts/stereo48.dts 2 0 0.7071067811865476
compare surround testdata/dts/surround51.dts 6 2 0.7071067811865476
compare lfe "$scratch/lfe.dts" 6 3 1.0
compare adpcm "$scratch/adpcm.dts" 2 0 0.7071067811865476
compare vq testdata/dts/vq-stereo.dts 2 0 0.7071067811865476
compare huffman-scale testdata/dts/vq-huffman-stereo.dts 2 0 0.7071067811865476
compare joint testdata/dts/joint-stereo.dts 2 1 0.7071067811865476
compare sum-difference testdata/dts/sumdiff-stereo.dts 2 0 0.7071067811865476
compare front-sum-difference testdata/dts/front-sumdiff-stereo.dts 2 0 0.7071067811865476
compare surround-sum-difference testdata/dts/surround-sumdiff-quad.dts 4 2 0.7071067811865476
