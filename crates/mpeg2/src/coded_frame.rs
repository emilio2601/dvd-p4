//! Complete coded-frame metadata assembled from one frame picture or a pair of
//! field pictures.

use crate::{
    FieldParity, PictureCodingExtension, PictureCodingType, PictureHeader, PictureStructure,
};

/// Half-open byte range occupied by one coded picture in the elementary stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodedPictureRange {
    /// Picture start-code prefix byte.
    pub start: u64,
    /// First byte of the terminating non-slice boundary, or clean EOF.
    pub end: u64,
}

/// Syntax and decode accounting retained for one coded picture.
///
/// A frame picture is one complete coded frame. A field picture contributes one
/// half of a complete coded frame, so field-pair output retains one value for
/// each field rather than choosing a representative header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodedPictureInfo {
    /// Header that introduced this coded picture.
    pub header: PictureHeader,
    /// Validated coding controls used to reconstruct this coded picture.
    pub coding: PictureCodingExtension,
    /// Number of slices contributing to this coded picture.
    pub slice_count: u16,
    /// Half-open source range retained independently for this picture.
    pub source_range: CodedPictureRange,
}

impl CodedPictureInfo {
    /// Returns the parity of a field picture, or `None` for a frame picture.
    #[must_use]
    pub const fn field_parity(&self) -> Option<FieldParity> {
        match self.coding.picture_structure {
            PictureStructure::TopField => Some(FieldParity::Top),
            PictureStructure::BottomField => Some(FieldParity::Bottom),
            PictureStructure::Frame => None,
        }
    }
}

/// Normative coding type of one complete coded frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodedFrameKind {
    /// An I frame picture, I/I pair, or I/P pair.
    I,
    /// A P frame picture or P/P pair.
    P,
    /// A B frame picture or B/B pair.
    B,
}

impl CodedFrameKind {
    /// Whether the completed frame may be retained as a prediction anchor.
    #[must_use]
    pub const fn is_reference(self) -> bool {
        !matches!(self, Self::B)
    }

    /// Whether the frame begins with intra-coded picture syntax.
    #[must_use]
    pub const fn starts_with_intra(self) -> bool {
        matches!(self, Self::I)
    }
}

/// Validated complete coded-frame syntax.
///
/// Construction is sealed so callers cannot forge an invalid frame/field
/// relationship; inspect members through the accessor methods.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodedFrameSyntax {
    representation: CodedFrameRepresentation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CodedFrameRepresentation {
    Frame(CodedPictureInfo),
    Fields(CodedPictureInfo, CodedPictureInfo),
}

/// Invalid complete-frame syntax presented to [`CodedFrameSyntax`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodedFrameSyntaxError {
    /// The frame variant contains field-picture syntax.
    FrameStructureExpected {
        /// Actual picture structure.
        actual: PictureStructure,
    },
    /// A field-pair member contains frame-picture syntax.
    FieldStructureExpected {
        /// Zero for the first member and one for the second member.
        index: u8,
        /// Actual picture structure.
        actual: PictureStructure,
    },
    /// Both members of a pair have the same parity.
    MatchingFieldParity {
        /// Duplicated field parity.
        parity: FieldParity,
    },
    /// The two field coding types do not form a supported complete frame.
    InvalidFieldCodingTypes {
        /// First field coding type.
        first: PictureCodingType,
        /// Second field coding type.
        second: PictureCodingType,
    },
}

impl CodedFrameSyntax {
    /// Constructs and validates one frame-picture representation.
    ///
    /// # Errors
    ///
    /// Returns [`CodedFrameSyntaxError::FrameStructureExpected`] when `picture`
    /// contains field-picture syntax.
    pub fn frame(picture: CodedPictureInfo) -> Result<Self, CodedFrameSyntaxError> {
        let syntax = Self {
            representation: CodedFrameRepresentation::Frame(picture),
        };
        syntax.validate()?;
        Ok(syntax)
    }

    /// Constructs and validates one field-pair representation.
    ///
    /// # Errors
    ///
    /// Returns a typed error for a frame-picture member, matching parities, or
    /// an invalid coding-type pair.
    pub fn fields(
        first: CodedPictureInfo,
        second: CodedPictureInfo,
    ) -> Result<Self, CodedFrameSyntaxError> {
        let syntax = Self {
            representation: CodedFrameRepresentation::Fields(first, second),
        };
        syntax.validate()?;
        Ok(syntax)
    }

    /// Validates the complete-frame relationship represented by this value.
    ///
    /// Frame pictures must carry frame structure. Field pairs must contain
    /// opposite parities and one of I/I, I/P, P/P, or B/B coding types.
    /// Temporal-reference pairing depends on sequence `low_delay` state and is
    /// therefore validated by the sequence-aware decoder rather than this
    /// syntax-only type.
    ///
    /// # Errors
    ///
    /// Returns the first invalid complete-frame relationship.
    pub fn validate(&self) -> Result<(), CodedFrameSyntaxError> {
        match self.representation {
            CodedFrameRepresentation::Frame(picture) => {
                if picture.coding.picture_structure != PictureStructure::Frame {
                    return Err(CodedFrameSyntaxError::FrameStructureExpected {
                        actual: picture.coding.picture_structure,
                    });
                }
            }
            CodedFrameRepresentation::Fields(first, second) => {
                let Some(first_parity) = first.field_parity() else {
                    return Err(CodedFrameSyntaxError::FieldStructureExpected {
                        index: 0,
                        actual: first.coding.picture_structure,
                    });
                };
                let Some(second_parity) = second.field_parity() else {
                    return Err(CodedFrameSyntaxError::FieldStructureExpected {
                        index: 1,
                        actual: second.coding.picture_structure,
                    });
                };
                if first_parity == second_parity {
                    return Err(CodedFrameSyntaxError::MatchingFieldParity {
                        parity: first_parity,
                    });
                }
                if field_pair_kind(first.header.coding_type, second.header.coding_type).is_none() {
                    return Err(CodedFrameSyntaxError::InvalidFieldCodingTypes {
                        first: first.header.coding_type,
                        second: second.header.coding_type,
                    });
                }
            }
        }
        Ok(())
    }

    /// Returns the complete frame's prediction role after validating its syntax.
    ///
    /// # Errors
    ///
    /// Returns the same relationship errors as [`Self::validate`].
    pub fn kind(&self) -> Result<CodedFrameKind, CodedFrameSyntaxError> {
        self.validate()?;
        match self.representation {
            CodedFrameRepresentation::Frame(picture) => Ok(match picture.header.coding_type {
                PictureCodingType::I => CodedFrameKind::I,
                PictureCodingType::P => CodedFrameKind::P,
                PictureCodingType::B => CodedFrameKind::B,
            }),
            CodedFrameRepresentation::Fields(first, second) => {
                field_pair_kind(first.header.coding_type, second.header.coding_type).ok_or(
                    CodedFrameSyntaxError::InvalidFieldCodingTypes {
                        first: first.header.coding_type,
                        second: second.header.coding_type,
                    },
                )
            }
        }
    }

    /// Returns the contributing coded pictures' temporal references.
    ///
    /// A frame picture has no second value. Field pairs preserve both values
    /// because low-delay sequence rules may permit them to differ.
    #[must_use]
    pub const fn temporal_references(&self) -> (u16, Option<u16>) {
        match self.representation {
            CodedFrameRepresentation::Frame(picture) => (picture.header.temporal_reference, None),
            CodedFrameRepresentation::Fields(first, second) => (
                first.header.temporal_reference,
                Some(second.header.temporal_reference),
            ),
        }
    }

    /// Returns the first coded picture contributing to the frame.
    #[must_use]
    pub const fn first_picture(&self) -> &CodedPictureInfo {
        match &self.representation {
            CodedFrameRepresentation::Frame(picture) => picture,
            CodedFrameRepresentation::Fields(first, _) => first,
        }
    }

    /// Returns the second coded picture for a field pair.
    #[must_use]
    pub const fn second_picture(&self) -> Option<&CodedPictureInfo> {
        match &self.representation {
            CodedFrameRepresentation::Frame(_) => None,
            CodedFrameRepresentation::Fields(_, second) => Some(second),
        }
    }

    /// Returns the requested member of a field pair, independent of coded order.
    ///
    /// Returns `None` for a frame picture or an unvalidated pair that lacks the
    /// requested parity.
    #[must_use]
    pub fn field(&self, parity: FieldParity) -> Option<&CodedPictureInfo> {
        let CodedFrameRepresentation::Fields(first, second) = &self.representation else {
            return None;
        };
        if first.field_parity() == Some(parity) {
            Some(first)
        } else if second.field_parity() == Some(parity) {
            Some(second)
        } else {
            None
        }
    }

    /// Returns the sum of the contributing coded-picture slice counts.
    #[must_use]
    pub const fn slice_count(&self) -> u32 {
        match self.representation {
            CodedFrameRepresentation::Frame(picture) => picture.slice_count as u32,
            CodedFrameRepresentation::Fields(first, second) => {
                first.slice_count as u32 + second.slice_count as u32
            }
        }
    }
}

const fn field_pair_kind(
    first: PictureCodingType,
    second: PictureCodingType,
) -> Option<CodedFrameKind> {
    match (first, second) {
        (PictureCodingType::I, PictureCodingType::I | PictureCodingType::P) => {
            Some(CodedFrameKind::I)
        }
        (PictureCodingType::P, PictureCodingType::P) => Some(CodedFrameKind::P),
        (PictureCodingType::B, PictureCodingType::B) => Some(CodedFrameKind::B),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        IntraDcPrecision, PictureCodingFlags, StreamPosition,
        coded_frame::{CodedFrameKind, CodedFrameSyntax, CodedFrameSyntaxError, CodedPictureInfo},
    };

    use super::{
        CodedPictureRange, PictureCodingExtension, PictureCodingType, PictureHeader,
        PictureStructure,
    };

    fn picture(
        temporal_reference: u16,
        coding_type: PictureCodingType,
        structure: PictureStructure,
        slice_count: u16,
    ) -> CodedPictureInfo {
        CodedPictureInfo {
            header: PictureHeader {
                position: StreamPosition::byte(10),
                temporal_reference,
                coding_type,
                vbv_delay: 0xffff,
                extra_information_bytes: 0,
            },
            coding: PictureCodingExtension {
                position: StreamPosition::byte(20),
                f_code: [[1; 2]; 2],
                intra_dc_precision: IntraDcPrecision::EightBit,
                picture_structure: structure,
                flags: PictureCodingFlags::from_test_bits(0),
                composite_display: None,
            },
            slice_count,
            source_range: CodedPictureRange { start: 6, end: 30 },
        }
    }

    #[test]
    fn retains_both_fields_in_coded_order_and_indexes_by_parity() {
        let first = picture(7, PictureCodingType::I, PictureStructure::BottomField, 2);
        let second = picture(7, PictureCodingType::P, PictureStructure::TopField, 3);
        let syntax = CodedFrameSyntax::fields(first, second).expect("valid I/P field pair");

        assert_eq!(syntax.kind(), Ok(CodedFrameKind::I));
        assert_eq!(syntax.first_picture(), &first);
        assert_eq!(syntax.second_picture(), Some(&second));
        assert_eq!(syntax.field(crate::FieldParity::Bottom), Some(&first));
        assert_eq!(syntax.field(crate::FieldParity::Top), Some(&second));
        assert_eq!(syntax.slice_count(), 5);
    }

    #[test]
    fn derives_frame_and_pair_reference_roles() {
        let intra =
            CodedFrameSyntax::frame(picture(0, PictureCodingType::I, PictureStructure::Frame, 1))
                .expect("valid I frame picture");
        assert_eq!(intra.kind(), Ok(CodedFrameKind::I));
        assert!(intra.kind().expect("validated kind").is_reference());
        assert!(intra.kind().expect("validated kind").starts_with_intra());

        let b_pair = CodedFrameSyntax::fields(
            picture(2, PictureCodingType::B, PictureStructure::TopField, 1),
            picture(2, PictureCodingType::B, PictureStructure::BottomField, 1),
        )
        .expect("valid B/B pair");
        assert_eq!(b_pair.kind(), Ok(CodedFrameKind::B));
        assert!(!b_pair.kind().expect("validated kind").is_reference());
    }

    #[test]
    fn rejects_same_parity_before_later_pair_checks() {
        let error = CodedFrameSyntax::fields(
            picture(3, PictureCodingType::I, PictureStructure::TopField, 1),
            picture(4, PictureCodingType::P, PictureStructure::TopField, 1),
        )
        .expect_err("same-parity pair is invalid");

        assert_eq!(
            error,
            CodedFrameSyntaxError::MatchingFieldParity {
                parity: crate::FieldParity::Top,
            }
        );
    }

    #[test]
    fn preserves_low_delay_temporal_references_and_rejects_invalid_coding_types() {
        let low_delay_pair = CodedFrameSyntax::fields(
            picture(3, PictureCodingType::P, PictureStructure::TopField, 1),
            picture(4, PictureCodingType::P, PictureStructure::BottomField, 1),
        )
        .expect("temporal-reference validation requires sequence low-delay state");
        assert_eq!(low_delay_pair.temporal_references(), (3, Some(4)));

        assert!(matches!(
            CodedFrameSyntax::fields(
                picture(3, PictureCodingType::P, PictureStructure::TopField, 1),
                picture(3, PictureCodingType::I, PictureStructure::BottomField, 1),
            ),
            Err(CodedFrameSyntaxError::InvalidFieldCodingTypes {
                first: PictureCodingType::P,
                second: PictureCodingType::I,
            })
        ));
    }
}
