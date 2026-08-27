//! Picture-wide block coding controls from ITU-T H.262 (02/2000), second
//! edition, clauses 6.3.10, 7.2.2.1, and 7.3.

use crate::{IntraDcPrecision, PictureCodingExtension};

/// Transform-coefficient VLC selected by `intra_vlc_format`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntraVlcFormat {
    /// Default intra coefficient table selected by syntax value zero.
    Default,
    /// Alternate intra coefficient table selected by syntax value one.
    Alternate,
}

/// Inverse scan selected by `alternate_scan`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoefficientScan {
    /// Default zigzag scan selected by syntax value zero.
    ZigZag,
    /// Alternate vertical scan selected by syntax value one.
    Alternate,
}

/// Validated picture-wide controls affecting coefficient decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PictureBlockCodingOptions {
    /// Precision of the intra DC coefficient.
    pub dc_precision: IntraDcPrecision,
    /// Selected intra transform-coefficient VLC.
    pub vlc_format: IntraVlcFormat,
    /// Selected coefficient inverse scan.
    pub scan: CoefficientScan,
}

impl PictureBlockCodingOptions {
    /// Initial supported-subset controls.
    pub const DEFAULT: Self = Self {
        dc_precision: IntraDcPrecision::EightBit,
        vlc_format: IntraVlcFormat::Default,
        scan: CoefficientScan::ZigZag,
    };

    /// Derives block controls from a validated picture-coding extension.
    #[must_use]
    pub const fn for_picture(coding: PictureCodingExtension) -> Self {
        Self {
            dc_precision: coding.intra_dc_precision,
            vlc_format: if coding.flags.intra_vlc_format() {
                IntraVlcFormat::Alternate
            } else {
                IntraVlcFormat::Default
            },
            scan: if coding.flags.alternate_scan() {
                CoefficientScan::Alternate
            } else {
                CoefficientScan::ZigZag
            },
        }
    }
}

impl Default for PictureBlockCodingOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Compatibility name for picture-wide block coding controls.
pub type IntraCodingOptions = PictureBlockCodingOptions;
