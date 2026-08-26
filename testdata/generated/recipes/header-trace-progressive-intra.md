# Progressive intra header-trace fixture

This parser-only fixture is independently hand-assembled from ITU-T H.262
(02/2000), clauses 6.2.2.1, 6.2.2.3, 6.2.2.6, 6.2.3, 6.2.3.1, and 6.2.4.
It is not generator or decoder output and does not use production packing code,
tables, or algorithms.

The sequence header and sequence extension are the same Main Profile/Main
Level, progressive 720x576, 25 fps fields documented by
`sequence-main-progressive.md`. They are followed by:

```text
group_header
  time_code                    0:00:00:00
  closed_gop                  1
  broken_link                 0

picture_header
  temporal_reference          0
  picture_coding_type         1 (I)
  vbv_delay                   0xffff
  extra_bit_picture           0

picture_coding_extension
  extension identifier        8
  f_code                      15, 15, 15, 15
  intra_dc_precision          0 (8 bit)
  picture_structure           3 (frame)
  top_field_first             0
  frame_pred_frame_dct        1
  concealment_motion_vectors  0
  q_scale_type                0
  intra_vlc_format            0
  alternate_scan              0
  repeat_first_field          0
  chroma_420_type             1
  progressive_frame           1
  composite_display_flag      0

slice_start_code              0x01 (row zero)
  quantiser_scale_code        8
  slice_extension_flag        0
  first macroblock bit        1 (deliberately not decoded)
```

A sequence-end code closes the stream. The single macroblock bit is only a
sentinel proving that the slice header does not consume macroblock syntax; this
fixture is not a complete decodable picture and must never be sent to a pixel
decoder.
