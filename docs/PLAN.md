# Implementation plan

## Current status

`docs/MPEG2_SUBSET.md` is the sole authoritative current elementary-decoder
contract. Feature-specific notes explain that implementation but do not widen
the accepted set.

The repository, typed MPEG-2 header parser, scalar reconstruction pipeline, host
validation tools, and supported elementary-video decoder are operational.
Decoder output consists of immutable frames in presentation order plus
`FormatChanged` and `StreamEnded { position, reason }` events. The manifest gate
separately validates parser, result/event, identity-keyed frame-hash, aggregate
decoder, and black-box oracle evidence.

## Next gates

1. Validate ESP32-P4 allocation, microSD input, diagnostics, host parity, memory
   use, and throughput on physical hardware. This remains deferred until a board
   is available; performance is measured, not assumed.
2. Begin Program Stream, audio, DVD filesystem/navigation, and display work only
   from trustworthy elementary-decoder regression and conformance results.
3. Consider reserved-extension tolerance, damaged-stream recovery, MPEG-1
   compatibility, and broader authored-material coverage as explicit future
   contract changes.

## Milestone history

- M0 established repository boundaries, streaming primitives, host inspection,
  and ESP-IDF compile smoke.
- M1 established specification-indexed typed header parsing and unsupported
  feature errors.
- M2 began with progressive intra frames, then grew through the current scalar
  elementary-decoder contract. Its original name is historical, not a scope
  declaration.
- M3 is the deferred physical ESP32-P4 parity gate described above.

## Parallel work policy

Independent work may own specification-indexed tests, the host manifest harness,
ESP packaging, or an agreed codec module. One integration owner controls shared
types, workspace manifests, frame ownership, and decoder state; overlapping
decode-path edits remain serialized.
