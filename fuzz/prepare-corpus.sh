#!/bin/sh
set -eu

mkdir -p corpus

generated=corpus/generated
staging=$(mktemp -d corpus/.generated.XXXXXX)
trap 'rm -rf "$staging"' EXIT HUP INT TERM

mkdir -p corpus/stream_parser corpus/progressive_decoder corpus/intra_decoder
mkdir -p "$staging/stream_parser" "$staging/progressive_decoder"

for target in stream_parser progressive_decoder; do
    for fixture in ../testdata/generated/streams/*.m2v; do
        [ -e "$fixture" ] || continue
        name=${fixture##*/}
        destination="$staging/$target/$name"
        if [ -e "$destination" ]; then
            echo "duplicate generated seed name: $name" >&2
            exit 1
        fi
        cp "$fixture" "$destination"
    done
    for fixture in ../testdata/generated/streams/*.hex ../testdata/generated/malformed/*.hex; do
        [ -e "$fixture" ] || continue
        name=${fixture##*/}
        destination="$staging/$target/${name%.hex}.m2v"
        if [ -e "$destination" ]; then
            echo "duplicate generated seed name: ${name%.hex}.m2v" >&2
            exit 1
        fi
        xxd -r -p "$fixture" "$destination"
    done
done

rm -rf "$generated"
mv "$staging" "$generated"
trap - EXIT HUP INT TERM
