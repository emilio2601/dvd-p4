// Syntax owns literal codewords, legal signalling, marker positions and parser errors.
// Transport partition coverage belongs to the streaming suite.

mod support;

#[path = "syntax/field_picture_parser.rs"]
mod field_picture_parser;
#[path = "syntax/intra_dc.rs"]
mod intra_dc;
#[path = "syntax/macroblock_headers.rs"]
mod macroblock_headers;
#[path = "syntax/picture_headers.rs"]
mod picture_headers;
#[path = "syntax/picture_metadata_extensions.rs"]
mod picture_metadata_extensions;
#[path = "syntax/quant_matrix_extensions.rs"]
mod quant_matrix_extensions;
#[path = "syntax/sequence_headers.rs"]
mod sequence_headers;
#[path = "syntax/stream_headers.rs"]
mod stream_headers;

#[path = "support/field.rs"]
mod field_fixture;
#[path = "support/syntax.rs"]
mod literals;
