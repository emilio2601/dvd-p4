# MPEG-2 progressive-frame reconstruction

This scoped design note records the original progressive integration. The sole
current decoder contract, including later interlaced and field-picture work, is
`docs/MPEG2_SUBSET.md`.

## Normative basis

The integration is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 6.1.1.4, 6.1.2 through 6.1.2.2, 6.2.3.7,
6.2.4 through 6.2.6, 6.3.16 through 6.3.18, and 7.1, plus Table 8-5.
The official publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The additional H.262 clauses and tables for quantizer matrices and progressive
P/B prediction/reference behavior are indexed in
`docs/MPEG2_QUANTIZER_MATRICES.md`, `docs/MPEG2_PROGRESSIVE_P_PICTURES.md`, and
`docs/MPEG2_PROGRESSIVE_B_PICTURES.md`.

Clause 6.1.2 defines a slice as one or more consecutive macroblocks, forbids
slice overlap, confines the first and last macroblocks to one row, and orders
slices in raster-scan order. Clause 6.1.2.2 requires complete macroblock
coverage for restricted slice structure, and Table 8-5 applies that structure
to the accepted Main Profile bitstream. Clause 6.2.3.7 defines picture data as
one or more slices and ends it when the next start code is not a slice start
code.

## Streaming state and coverage

The start-code assembler reports the start code that closes each retained unit.
The decoder therefore knows whether another slice follows as soon as the prior
slice is complete; it does not need to retain the following unit's payload.
Header parsing and supported-subset validation use the same ordered state as the
header tracer.

After a validated picture-coding extension, the decoder derives `FrameLayout`
from the current sequence and requests exactly one unique writable frame through
the caller's `FrameStore`. The active picture also snapshots the sequence's
fixed-size, raster-order intra and non-intra matrices. Each slice is independently
initialized and reconstructed into that same frame through the applicable scalar
I-, P-, or B-picture path.

A common intra or non-intra download in a quantizer-matrix extension is accepted
only after the picture-coding extension and before the first slice. It replaces
the applicable matrix in both active-picture and persistent sequence state. The
active picture also stores the picture's linear or non-linear quantizer scale
mapping; macroblock scale-code updates use that same mapping without adding
per-macroblock storage. P/B motion, residual, and predictor rules are specified
in the corresponding progressive-picture design notes.

Because accepted slices are consecutive, non-overlapping, raster ordered, and
must cover the picture, coverage is represented by one bounded
`next_uncovered_address` value:

- a slice beginning below that address overlaps reconstructed macroblocks;
- a slice beginning above it leaves an irreversible missing region;
- a slice beginning at it extends contiguous coverage through its final
  macroblock;
- a non-slice boundary completes the picture only when the value equals the
  macroblock-rounded frame area.

This representation has no picture-sized allocation and is independent of
platform, chunking, or slice partitioning.

## Completion and failure boundary

A fully covered picture is emitted only when the following non-slice start code
is observed or `finish_step` confirms clean EOF after decoding the final slice.
During streaming, complete coverage alone is insufficient because another
slice could still violate overlap or ordering rules. At EOF, final-slice syntax
and complete raster coverage provide the equivalent terminal boundary. The
decoder keeps the completed frame private until `FrameStore::freeze` converts
it to an immutable owned handle. A pull step returns that handle by value; the
caller may retain or enqueue it before requesting further decoding without
copying pixel storage.

For a complete I/P picture, the decoder installs the frozen handle as the future
anchor. Completing the next I/P emits the previous future and rotates it to the
past role. A complete B picture is frozen and emitted immediately without being
retained. An explicit sequence end or accepted clean EOF flushes the final
delayed anchor before `StreamEnded { position, reason }`. All publication and
rotation occur only at successful completion boundaries.

An invalid header, allocation failure, malformed or truncated slice, overlap,
or missing region prevents emission of the current picture. Macroblocks
completed before a later slice failure may have modified the private current
frame, but that frame is discarded and never exposed as a completed picture.
Pictures emitted before a failure in later stream syntax remain valid.
