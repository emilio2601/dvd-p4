//! Shared platform playback services. Platforms own allocation and I/O policy;
//! format and codec implementations remain in the portable `no_std` crates.
pub mod audio;
pub mod audio_end;
pub mod caption_render;
pub mod captions;
pub mod navigation;
pub mod overlay;
pub mod preroll;
pub mod seek;
