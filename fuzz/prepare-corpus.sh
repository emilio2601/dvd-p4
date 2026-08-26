#!/bin/sh
set -eu

mkdir -p corpus/stream_parser corpus/intra_decoder

for target in stream_parser intra_decoder; do
    cp ../testdata/generated/streams/intra-720x480-ntsc.m2v "corpus/$target/ntsc.m2v"
    cp ../testdata/generated/streams/intra-720x576-pal.m2v "corpus/$target/pal.m2v"
    for fixture in ../testdata/generated/streams/*.hex ../testdata/generated/malformed/*.hex; do
        name=${fixture##*/}
        xxd -r -p "$fixture" "corpus/$target/${name%.hex}.m2v"
    done
done
