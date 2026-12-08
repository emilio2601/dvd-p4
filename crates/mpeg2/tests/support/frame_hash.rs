//! Visible planar-frame hashing for reconstructed progressive 4:2:0 pictures.
//!
//! Plane dimensions and order follow ITU-T H.262 (02/2000), clauses 6.1.1.2,
//! 6.1.1.8, and 6.1.3. SHA-256 is defined by NIST FIPS 180-4.

use sha2::{Digest, Sha256};

use dvd_p4_mpeg2::{ChromaFormat, FrameLayout};

/// SHA-256 metadata for one visible planar 8-bit 4:2:0 frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleFrameHash {
    /// Visible luma width in samples.
    pub visible_width: u16,
    /// Visible luma height in samples.
    pub visible_height: u16,
    /// Chroma sampling represented by the hashed planes.
    pub chroma_format: ChromaFormat,
    /// Bits per hashed Y, Cb, or Cr sample.
    pub bit_depth: u8,
    /// SHA-256 over visible Y rows, followed by visible Cb and Cr rows.
    pub sha256: [u8; 32],
}

/// Caller storage cannot provide every sample named by its frame layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleFrameHashError {
    /// Bytes required by the complete coded frame layout.
    pub required: usize,
    /// Bytes available in caller storage.
    pub actual: usize,
}

/// Hashes visible samples in Y, Cb, then Cr plane order with SHA-256.
///
/// Each plane is traversed from its top row to its bottom row and from left to
/// right within a row. Coded columns, coded rows, and stride bytes outside the
/// visible dimensions are excluded. The function uses fixed-size hasher state
/// and performs no allocation.
///
/// # Errors
///
/// Returns [`VisibleFrameHashError`] without reading the frame when `frame` is
/// shorter than [`FrameLayout::allocation_len`].
pub fn hash_visible_frame(
    layout: FrameLayout,
    frame: &[u8],
) -> Result<VisibleFrameHash, VisibleFrameHashError> {
    if frame.len() < layout.allocation_len() {
        return Err(VisibleFrameHashError {
            required: layout.allocation_len(),
            actual: frame.len(),
        });
    }

    let mut hasher = Sha256::new();
    update_plane(
        &mut hasher,
        frame,
        0,
        layout.y_stride,
        usize::from(layout.visible_width),
        usize::from(layout.visible_height),
    );
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    update_plane(
        &mut hasher,
        frame,
        layout.cb_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
    );
    update_plane(
        &mut hasher,
        frame,
        layout.cr_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
    );

    Ok(VisibleFrameHash {
        visible_width: layout.visible_width,
        visible_height: layout.visible_height,
        chroma_format: ChromaFormat::Chroma420,
        bit_depth: 8,
        sha256: hasher.finalize().into(),
    })
}

fn update_plane(
    hasher: &mut Sha256,
    frame: &[u8],
    offset: usize,
    stride: usize,
    visible_width: usize,
    visible_height: usize,
) {
    for row in 0..visible_height {
        let row_start = offset + row * stride;
        hasher.update(&frame[row_start..row_start + visible_width]);
    }
}
