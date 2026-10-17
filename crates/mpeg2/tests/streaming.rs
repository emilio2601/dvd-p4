// Streaming owns input partitions, consumed prefixes, EOF/reset and frame ownership.
// Its representative matrix covers I/P/B, fields, padding and late failures.

mod support;

#[path = "streaming/stream_robustness.rs"]
mod stream_robustness;
#[path = "streaming/streaming_decoder.rs"]
mod streaming_decoder;

#[path = "support/stream.rs"]
mod probes;
