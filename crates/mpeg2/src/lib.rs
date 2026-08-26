#![no_std]
#![doc = "Incremental MPEG-1/2 video elementary-stream decoding."]

extern crate alloc;

mod bitreader;
mod error;
mod picture;
mod sequence;
mod start_code;
mod stream;
mod unit;

pub use bitreader::{BitReader, BitReaderError};
pub use error::{
    DecodeError, IncompleteError, LimitError, LimitKind, MalformedError, MalformedKind,
    StreamExpectation, StreamPosition, SyntaxContext, SyntaxField, UnsupportedError,
    UnsupportedKind,
};
pub use picture::{
    CompositeDisplay, GroupHeader, IntraDcPrecision, PictureCodingExtension, PictureCodingFlags,
    PictureHeader, SliceHeader, TimeCode, parse_group_header, parse_picture_coding_extension,
    parse_picture_header, parse_slice_header, validate_group_header, validate_picture_subset,
};
pub use sequence::{
    AspectRatio, ChromaFormat, FrameRate, SequenceExtension, SequenceHeader, SequenceParameters,
    parse_sequence_extension, parse_sequence_header, validate_sequence_subset,
};
pub use start_code::{StartCode, StartCodeKind, StartCodeScanner};
pub use stream::{HeaderTraceEvent, Mpeg2HeaderParser};
pub use unit::{StartCodeUnit, StartCodeUnitAssembler};

/// Limits applied before allocating or decoding sequence-controlled data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeLimits {
    /// Maximum visible or coded width.
    pub max_width: u16,
    /// Maximum visible or coded height.
    pub max_height: u16,
    /// Maximum bytes retained for one start-code unit.
    pub max_unit_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_width: 720,
            max_height: 576,
            max_unit_bytes: 512 * 1_024,
        }
    }
}

/// MPEG picture coding type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureCodingType {
    /// Intra-coded picture.
    I,
    /// Forward-predicted picture.
    P,
    /// Bidirectionally predicted picture.
    B,
}

/// MPEG-2 picture structure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureStructure {
    /// Top field only.
    TopField,
    /// Bottom field only.
    BottomField,
    /// Complete frame picture.
    Frame,
}

/// Layout of one planar 8-bit YUV420 frame allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameLayout {
    /// Visible luma width.
    pub visible_width: u16,
    /// Visible luma height.
    pub visible_height: u16,
    /// Allocated luma width after macroblock padding.
    pub coded_width: u16,
    /// Allocated luma height after macroblock padding.
    pub coded_height: u16,
    /// Bytes between adjacent luma rows.
    pub y_stride: usize,
    /// Bytes between adjacent chroma rows.
    pub chroma_stride: usize,
}

impl FrameLayout {
    /// Total bytes required by contiguous Y, Cb, and Cr planes.
    #[must_use]
    pub const fn allocation_len(self) -> usize {
        let y = self.y_stride * self.coded_height as usize;
        let chroma_rows = self.coded_height as usize / 2;
        y + 2 * self.chroma_stride * chroma_rows
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeLimits, FrameLayout};

    #[test]
    fn default_limits_cover_pal_dvd_video() {
        let limits = DecodeLimits::default();
        assert_eq!((limits.max_width, limits.max_height), (720, 576));
    }

    #[test]
    fn ntsc_yuv420_allocation_size_is_stable() {
        let layout = FrameLayout {
            visible_width: 720,
            visible_height: 480,
            coded_width: 720,
            coded_height: 480,
            y_stride: 720,
            chroma_stride: 360,
        };
        assert_eq!(layout.allocation_len(), 518_400);
    }
}
