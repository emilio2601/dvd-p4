//! Shared platform playback services. Platforms own allocation and I/O policy;
//! format and codec implementations remain in the portable `no_std` crates.
pub mod angle;
pub mod audio;
pub mod audio_end;
pub mod caption_render;
pub mod captions;
pub mod demux;
pub mod mp2_audio;
pub mod navigation;
pub mod overlay;
pub mod preroll;
pub mod seek;
pub mod video_format;
pub mod vob_route;
