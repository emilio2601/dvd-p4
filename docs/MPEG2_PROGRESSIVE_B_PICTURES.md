# MPEG-2 progressive B frame pictures

## Normative basis and scope

The implementation is independently derived from **ITU-T Recommendation H.262
(02/2000), second edition**, clauses 4.1, 6.1.1.11, 6.1.2, 6.2.3 through
6.2.6, 6.3.8 through 6.3.11, 6.3.17 through 6.3.18, 7.2 through 7.6.8,
7.12, Figure 7-11, Annex B Tables B.1, B.4, B.9, B.10, and B.14, and Annex E
Table E.8. The official publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The accepted scope is Main Profile/Main Level progressive 4:2:0 frame I/P/B
pictures with `frame_pred_frame_dct`, `progressive_frame`, and
`chroma_420_type` set. Field prediction, field DCT, 16x8, dual-prime,
interlaced reconstruction, scalable syntax, MPEG-1, separate chroma matrices,
and damaged-stream recovery remain unsupported and never produce approximate
pixels.

## Macroblock and predictor state

The dedicated B slice state machine decodes all eleven semantic Table B.4
modes. Forward and backward PMV banks are independent. Slice entry resets both;
a decoded frame vector updates both slots of only its direction. Direction
changes preserve the inactive bank. Intra without concealment vectors resets
all PMVs, while normative concealment-vector syntax updates the forward bank and
marker without performing damaged-stream recovery.

Only address gaps after an explicit inter macroblock create skipped B
macroblocks. A skip inherits that macroblock's prediction direction, uses the
current applicable PMVs without updating them, has zero residual, and resets DC
predictors. The decoder does not infer leading or trailing skips, and rejects a
gap immediately after intra at the address-increment position.

Each macroblock uses draft quantizer, DC, PMV, and direction state. Forward
syntax precedes backward syntax. The draft commits only after all syntax,
reference bounds, residuals, and reconstruction succeed, so a truncated
backward vector cannot leak a completed forward PMV.

## Scalar prediction boundary

One allocation-free reconstruction call represents forward, backward, or
bidirectional prediction. It validates every active source plan before writing.
Each reference performs its own rounded half-sample interpolation first. The
bidirectional result is then `(forward + backward + 1) >> 1`; the spatial
residual is added once afterward and the final sample is saturated to 8 bits.
For 4:2:0, chroma-vector components use signed division by two with truncation
toward zero. This scalar boundary remains the correctness reference for any
later NEON implementation.

## Anchors and presentation order

The decoder retains fixed `past` and `future` I/P anchors. The future anchor is
also the delayed I/P output. A B picture uses past for forward prediction and
future for backward prediction, then emits immediately without becoming a
reference. Completing the next I/P emits the old future, rotates it to past,
and installs the new future. Sequence end emits the final future before
`StreamEnded { position, reason }`.

Consequently coded `I0 P3 B1 B2` emits `I0 B1 B2 P3`, directly implementing
clause 6.1.1.11 without a temporal-reference sorting queue. A past anchor is
optional for closed or broken leading-GOP B pictures: backward-only and intra
macroblocks remain decodable, while the first demanded forward mode returns an
exact `ForwardReferenceUnavailable` error.

Format changes flush an old delayed picture before `FormatChanged`. A compatible
same-layout anchor may remain usable for prediction; an incompatible anchor is
output-only. Open GOPs preserve the preceding anchor. Closed and broken-link
leading intervals mask it from forward prediction. `low_delay=1` rejects B and
publishes I/P immediately.

Failures are terminal. A failed writable candidate is never frozen or emitted,
anchors do not rotate, and no delayed anchor is flushed while unwinding the
error. Events emitted before the failure remain valid.

## Memory and validation

The core maximum is two frozen anchors plus one writable candidate. Shared
output aliases do not copy pixels, but every distinct consumer-retained frame
extends pool pressure. A conservative platform pool bound is three core slots
plus the number of distinct queued and consumer-held outputs.

Independent tests cover every Table B.4 code, direction PMVs, skip rules,
truncation positions, half-sample phases, rounded odd averages, residual order,
two-plan transactional bounds, anchor rotation, no-copy ownership, and every
stream split. `progressive-b-16x16-ibbp.hex` records literal syntax, coded and
presentation order, hashes, and provenance under the single schema-3 manifest.
The decoder fuzz target observes ordered metadata/hashes together with
allocation, freeze, and peak-live counts across whole, one-byte, and variable
partitions.
