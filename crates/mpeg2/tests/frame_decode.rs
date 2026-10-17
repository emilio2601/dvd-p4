// Frame/field integration owns reconstruction, reference selection and field-pair wiring.
// Each semantic fixture uses whole-stream input; streaming owns input partitions.

mod support;

#[path = "frame_decode/field_picture_decoder.rs"]
mod field_picture_decoder;
#[path = "frame_decode/field_picture_predicted.rs"]
mod field_picture_predicted;
#[path = "frame_decode/interlaced_frame_signaling.rs"]
mod interlaced_frame_signaling;

#[path = "support/field_decode.rs"]
mod field_driver;
#[path = "support/field.rs"]
mod field_fixture;
#[path = "support/interlaced.rs"]
mod interlaced_fixture;
#[path = "support/stream.rs"]
mod probes;

#[path = "frame_decode/intra_slices.rs"]
mod intra_slices;
