# MPEG-2 Program Stream demultiplexer

## Scope

`dvd-p4-mpeg-ps` is a portable `no_std` parser for the Program Stream layer
needed by the controlled VOB extent. It recognizes MPEG-2 pack headers,
length-delimited system and packet units, program end, MPEG-2 PES optional
headers, 33-bit PTS/DTS values, video stream IDs, and `private_stream_1`.
Navigation (`private_stream_2`), padding, maps, directories, MPEG audio, and
other recognized packet kinds are length-checked and skipped. The parser does
not interpret DVD private-stream payloads.

The caller supplies bounded unit storage. Input can end at any byte boundary;
the parser returns after one borrowed event so elementary-stream payloads can
be consumed before its storage is reused. A zero PES packet length and a unit
larger than 65,541 bytes are rejected in this constrained Program Stream
profile.

`VideoPtsAssociator` concatenates payload bytes for one selected video stream,
finds access-unit starts across PES boundaries, and records each PES PTS
against the picture start of the access unit it opens. An access unit opens at
its sequence or GOP header when one precedes the picture start, so a PES
boundary between that header and the picture start code does not detach the
timestamp. The fixed table is keyed by absolute elementary-stream byte offset
rather than decoder arrival order. Decoder output can therefore retrieve the
original timestamp after I/P/B presentation reordering. A second PTS before an
access-unit start is fatal rather than silently reassigning timing identity.
When the table is full, the lowest-offset entry is discarded: the decoder never
emitted that picture, so its timing falls back to inference instead of ending
playback.

## Normative basis

Syntax and timing fields are derived from **ITU-T Recommendation H.222.0,
October 2014, Information technology — Generic coding of moving pictures and
associated audio information: Systems**, which is the joint text of ISO/IEC
13818-1:

- clauses 2.4.3.6 and 2.4.3.7 define PES packet syntax, stream IDs, optional
  header flags, marker bits, PTS, DTS, packet payload boundaries, and the
  association of a timestamp with the first access unit commencing in a PES
  packet;
- clauses 2.5.3.1 and 2.5.3.2 define Program Stream ordering;
- clauses 2.5.3.3 and 2.5.3.4 define the MPEG-2 pack header, SCR, mux rate, and
  stuffing;
- clauses 2.5.3.5 and 2.5.3.6 define the length-delimited system header; and
- clause 2.5.3.7 applies the PES packet layer within a Program Stream.

The official [ITU publication record and October 2014 PDF](https://www.itu.int/rec/T-REC-H.222.0-201410-S/en)
identify the edition used here. Later editions add stream types outside this
MVP and do not change the parsed MPEG-2/DVD subset.

## Tests

Test byte strings are hand-assembled from the syntax clauses and do not use the
production timestamp or packet encoders. Every split point is exercised.
Negative cases cover bad start-code prefixes, marker bits, forbidden PTS/DTS
flags, header-length overrun, stuffing mismatch, truncation, and scratch bounds.
