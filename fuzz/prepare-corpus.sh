#!/bin/sh
set -eu

mkdir -p corpus/stream_parser corpus/intra_decoder

for target in stream_parser intra_decoder; do
    for fixture in ../testdata/generated/streams/*.m2v; do
        name=${fixture##*/}
        cp "$fixture" "corpus/$target/$name"
    done
    for fixture in ../testdata/generated/streams/*.hex ../testdata/generated/malformed/*.hex; do
        name=${fixture##*/}
        xxd -r -p "$fixture" "corpus/$target/${name%.hex}.m2v"
    done
done
