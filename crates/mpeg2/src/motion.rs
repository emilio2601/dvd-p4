//! Frame- and field-picture motion-vector syntax and predictor reconstruction from ITU-T
//! H.262 (02/2000), clauses 6.2.5.2.1, 7.6.3.1, 7.6.3.3, 7.6.3.4,
//! 7.6.3.6, Tables 7-7 through 7-10, Annex B Tables B.10 and B.11.

use crate::{
    BitReader, DecodeError, FieldParity, IncompleteError, MalformedError, MalformedKind,
    StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField, VlcEntry, VlcReadError, VlcTable,
    sequence::{read_bits, read_bool, read_marker},
    vlc::VlcLookup,
};

const PRIMARY_VECTOR: usize = 0;

// H.262 (02/2000), Annex B Table B.10. The non-zero sign bit is read
// separately by motion_vector().
#[allow(clippy::unreadable_literal)]
const MOTION_CODE_MAGNITUDES: &[VlcEntry<u8>] = &[
    VlcEntry::new(0b1, 1, 0),
    VlcEntry::new(0b01, 2, 1),
    VlcEntry::new(0b001, 3, 2),
    VlcEntry::new(0b0001, 4, 3),
    VlcEntry::new(0b000011, 6, 4),
    VlcEntry::new(0b0000101, 7, 5),
    VlcEntry::new(0b0000100, 7, 6),
    VlcEntry::new(0b0000011, 7, 7),
    VlcEntry::new(0b000001011, 9, 8),
    VlcEntry::new(0b000001010, 9, 9),
    VlcEntry::new(0b000001001, 9, 10),
    VlcEntry::new(0b0000010001, 10, 11),
    VlcEntry::new(0b0000010000, 10, 12),
    VlcEntry::new(0b0000001111, 10, 13),
    VlcEntry::new(0b0000001110, 10, 14),
    VlcEntry::new(0b0000001101, 10, 15),
    VlcEntry::new(0b0000001100, 10, 16),
];

const MOTION_CODE_TABLE: VlcTable<'static, u8> = match VlcTable::new(MOTION_CODE_MAGNITUDES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.10 declaration must be prefix-free"),
};

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static MOTION_CODE_LOOKUP: VlcLookup<'static, u8, 1024> =
    match VlcLookup::new::<1024>(MOTION_CODE_TABLE, 10) {
        Some(lookup) => lookup,
        None => panic!("Table B.10 must fit its ten-bit primary lookup"),
    };

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MotionVector {
    pub(crate) horizontal: i16,
    pub(crate) vertical: i16,
}

/// Supported frame-picture motion-vector organization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameMotionType {
    /// One frame-format vector predicts the complete macroblock.
    Frame,
    /// Two field-format vectors predict the top and bottom destination fields.
    Field,
    /// One coded field-format vector plus `dmvector`s predicts both fields.
    DualPrime,
}

/// One field-format vector and its selected reference-field parity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SelectedFieldMotion {
    pub(crate) field: FieldParity,
    /// Horizontal is in frame half-sample units; vertical is in field
    /// half-sample units, as defined by H.262 clause 7.6.3.1.
    pub(crate) vector: MotionVector,
}

/// Reconstructed vectors for one temporal direction in a frame picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FramePictureMotion {
    Frame(MotionVector),
    Field([SelectedFieldMotion; 2]),
}

/// Reconstructed vectors for one direction in a field picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FieldPictureMotionVectors {
    Field(SelectedFieldMotion),
    SixteenByEight([SelectedFieldMotion; 2]),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FieldPictureMotionSyntax {
    pub(crate) vectors: FieldPictureMotionVectors,
    pub(crate) selector_positions: [StreamPosition; 2],
}

/// Same- and opposite-parity vectors reconstructed for field dual-prime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FieldDualPrimeMotion {
    pub(crate) same: MotionVector,
    pub(crate) opposite: MotionVector,
}

/// Same-parity and two opposite-parity vectors for frame dual-prime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FrameDualPrimeMotion {
    pub(crate) same: MotionVector,
    pub(crate) opposite_top: MotionVector,
    pub(crate) opposite_bottom: MotionVector,
}

/// Temporal prediction direction used to select one independent PMV bank.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MotionDirection {
    Forward,
    Backward,
}

impl MotionDirection {
    const fn index(self) -> usize {
        match self {
            Self::Forward => 0,
            Self::Backward => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FrameMotionFCode {
    horizontal: u8,
    vertical: u8,
}

impl FrameMotionFCode {
    pub(crate) const fn new(horizontal: u8, vertical: u8) -> Option<Self> {
        if matches!(horizontal, 1..=9) && matches!(vertical, 1..=9) {
            Some(Self {
                horizontal,
                vertical,
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PmvState {
    // Indexed as [direction][frame-vector slot]. Resets deliberately cover both
    // temporal directions.
    vectors: [[MotionVector; 2]; 2],
}

impl PmvState {
    const fn vector(self, direction: MotionDirection, slot: usize) -> MotionVector {
        self.vectors[direction.index()][slot]
    }

    #[cfg(test)]
    const fn primary(self, direction: MotionDirection) -> MotionVector {
        self.vector(direction, PRIMARY_VECTOR)
    }

    fn update_frame(&mut self, direction: MotionDirection, vector: MotionVector) {
        self.vectors[direction.index()] = [vector; 2];
    }

    /// Returns the frame vector inherited by a skipped B macroblock.
    pub(crate) const fn current_frame_vector(self, direction: MotionDirection) -> MotionVector {
        self.vector(direction, PRIMARY_VECTOR)
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CodedMotionComponent {
    motion_code: i8,
    residual: u16,
}

/// Consumes one intra concealment vector and its marker as a single
/// transaction. The reconstructed vector is intentionally discarded.
#[cfg(test)]
pub(crate) fn consume_concealment_motion_vector(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<usize, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;

    consume_concealment_motion_vector_from_reader(&mut reader, base_offset, f_code, pmv)?;
    Ok(reader.position())
}

pub(crate) fn consume_concealment_motion_vector_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<(), DecodeError> {
    let mut draft = *pmv;
    let vector = decode_frame_motion_vector(
        reader,
        base_offset,
        f_code,
        draft.vector(MotionDirection::Forward, PRIMARY_VECTOR),
    )?;
    draft.update_frame(MotionDirection::Forward, vector);
    read_marker(reader, base_offset, SyntaxContext::MotionVector)?;

    *pmv = draft;
    Ok(())
}

/// Consumes one implicit field-based intra concealment vector and marker.
/// The reference-field selector and reconstructed vector are intentionally
/// discarded after their syntax and PMV effects have been validated.
pub(crate) fn consume_field_concealment_motion_vector(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<usize, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;

    consume_field_concealment_motion_vector_from_reader(&mut reader, base_offset, f_code, pmv)?;
    Ok(reader.position())
}

pub(crate) fn consume_field_concealment_motion_vector_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<(), DecodeError> {
    let mut draft = *pmv;
    let _field_select = read_bool(reader, base_offset, SyntaxContext::MotionVector)?;
    let vector = decode_field_picture_motion_vector(
        reader,
        base_offset,
        f_code,
        draft.vector(MotionDirection::Forward, PRIMARY_VECTOR),
    )?;
    draft.vectors[MotionDirection::Forward.index()] = [vector; 2];
    read_marker(reader, base_offset, SyntaxContext::MotionVector)?;

    *pmv = draft;
    Ok(())
}

/// Parses, reconstructs, and commits one frame-format motion vector.
///
/// Forward and backward predictors are independent. A complete horizontal and
/// vertical vector is decoded into a draft before the selected PMV bank is
/// committed, so a truncated second component leaves `pmv` unchanged.
#[cfg(test)]
pub(crate) fn consume_frame_motion_vector(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    direction: MotionDirection,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<(MotionVector, usize), DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let vector =
        consume_frame_motion_vector_from_reader(&mut reader, base_offset, direction, f_code, pmv)?;
    Ok((vector, reader.position()))
}

fn consume_frame_motion_vector_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    direction: MotionDirection,
    f_code: FrameMotionFCode,
    pmv: &mut PmvState,
) -> Result<MotionVector, DecodeError> {
    let mut draft = *pmv;
    let vector = decode_frame_motion_vector(
        reader,
        base_offset,
        f_code,
        draft.vector(direction, PRIMARY_VECTOR),
    )?;
    draft.update_frame(direction, vector);
    *pmv = draft;
    Ok(vector)
}

/// Parses all vectors for one temporal direction in a frame picture and
/// commits the corresponding PMV bank only after the complete vector set is
/// available. Field-format vertical vectors use field units for reconstruction
/// and are stored back in frame units, per H.262 clause 7.6.3.1.
#[cfg(test)]
pub(crate) fn consume_frame_picture_motion(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    direction: MotionDirection,
    f_code: FrameMotionFCode,
    motion_type: FrameMotionType,
    pmv: &mut PmvState,
) -> Result<(FramePictureMotion, usize), DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let motion = consume_frame_picture_motion_from_reader(
        &mut reader,
        base_offset,
        direction,
        f_code,
        motion_type,
        pmv,
    )?;
    Ok((motion, reader.position()))
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn consume_frame_picture_motion_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    direction: MotionDirection,
    f_code: FrameMotionFCode,
    motion_type: FrameMotionType,
    pmv: &mut PmvState,
) -> Result<FramePictureMotion, DecodeError> {
    match motion_type {
        FrameMotionType::Frame => {
            let vector = consume_frame_motion_vector_from_reader(
                reader,
                base_offset,
                direction,
                f_code,
                pmv,
            )?;
            return Ok(FramePictureMotion::Frame(vector));
        }
        FrameMotionType::Field => {}
        FrameMotionType::DualPrime => {
            unreachable!("dual-prime has interleaved dmvector syntax and a dedicated parser")
        }
    }

    let mut draft = *pmv;
    let mut selected = [
        SelectedFieldMotion {
            field: FieldParity::Top,
            vector: MotionVector::default(),
        },
        SelectedFieldMotion {
            field: FieldParity::Top,
            vector: MotionVector::default(),
        },
    ];

    for (slot, field_motion) in selected.iter_mut().enumerate() {
        let bottom = read_bool(reader, base_offset, SyntaxContext::MotionVector)?;
        let (vector, stored) = decode_frame_picture_field_motion_vector(
            reader,
            base_offset,
            f_code,
            draft.vector(direction, slot),
        )?;
        draft.vectors[direction.index()][slot] = stored;
        *field_motion = SelectedFieldMotion {
            field: if bottom {
                FieldParity::Bottom
            } else {
                FieldParity::Top
            },
            vector,
        };
    }

    *pmv = draft;
    Ok(FramePictureMotion::Field(selected))
}

/// Parses field-based or 16x8 vectors for one field-picture direction.
pub(crate) fn consume_field_picture_motion(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    direction: MotionDirection,
    f_code: FrameMotionFCode,
    sixteen_by_eight: bool,
    pmv: &mut PmvState,
) -> Result<(FieldPictureMotionSyntax, usize), DecodeError> {
    if sixteen_by_eight {
        let base_offset = unit.start_code.payload_offset;
        let mut reader = BitReader::new(unit.payload);
        skip_to_offset(&mut reader, bit_offset, base_offset)?;
        let mut draft = *pmv;
        let mut positions = [StreamPosition::byte(base_offset); 2];
        let mut selected = [SelectedFieldMotion {
            field: FieldParity::Top,
            vector: MotionVector::default(),
        }; 2];
        for (slot, field_motion) in selected.iter_mut().enumerate() {
            positions[slot] = StreamPosition::from_relative_bits(base_offset, reader.position());
            let bottom = read_bool(&mut reader, base_offset, SyntaxContext::MotionVector)?;
            let vector = decode_field_picture_motion_vector(
                &mut reader,
                base_offset,
                f_code,
                draft.vector(direction, slot),
            )?;
            draft.vectors[direction.index()][slot] = vector;
            *field_motion = SelectedFieldMotion {
                field: if bottom {
                    FieldParity::Bottom
                } else {
                    FieldParity::Top
                },
                vector,
            };
        }
        *pmv = draft;
        return Ok((
            FieldPictureMotionSyntax {
                vectors: FieldPictureMotionVectors::SixteenByEight(selected),
                selector_positions: positions,
            },
            reader.position(),
        ));
    }

    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let mut draft = *pmv;
    let bottom = read_bool(&mut reader, base_offset, SyntaxContext::MotionVector)?;
    let vector = decode_field_picture_motion_vector(
        &mut reader,
        base_offset,
        f_code,
        draft.vector(direction, PRIMARY_VECTOR),
    )?;
    draft.vectors[direction.index()] = [vector; 2];
    *pmv = draft;
    Ok((
        FieldPictureMotionSyntax {
            vectors: FieldPictureMotionVectors::Field(SelectedFieldMotion {
                field: if bottom {
                    FieldParity::Bottom
                } else {
                    FieldParity::Top
                },
                vector,
            }),
            selector_positions: [
                StreamPosition::from_relative_bits(base_offset, bit_offset),
                StreamPosition::from_relative_bits(base_offset, bit_offset),
            ],
        },
        reader.position(),
    ))
}

/// Parses interleaved motion-vector and dmvector syntax and derives the
/// opposite-parity vector for one field-picture dual-prime prediction.
pub(crate) fn consume_field_dual_prime_motion(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    f_code: FrameMotionFCode,
    destination: FieldParity,
    pmv: &mut PmvState,
) -> Result<(FieldDualPrimeMotion, usize), DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let predictor = pmv.vector(MotionDirection::Forward, PRIMARY_VECTOR);

    let horizontal = read_motion_component(&mut reader, base_offset, f_code.horizontal)?;
    let differential_horizontal = read_dmvector(&mut reader, base_offset)?;
    let vertical = read_motion_component(&mut reader, base_offset, f_code.vertical)?;
    let differential_vertical = read_dmvector(&mut reader, base_offset)?;
    let same = MotionVector {
        horizontal: reconstruct_component(horizontal, f_code.horizontal, predictor.horizontal),
        vertical: reconstruct_component(vertical, f_code.vertical, predictor.vertical),
    };
    let opposite = derive_field_dual_prime_vector(
        same,
        MotionVector {
            horizontal: differential_horizontal,
            vertical: differential_vertical,
        },
        destination,
    );

    pmv.vectors[MotionDirection::Forward.index()] = [same; 2];
    Ok((FieldDualPrimeMotion { same, opposite }, reader.position()))
}

/// Parses one frame-picture dual-prime vector and derives both opposite-parity
/// vectors. H.262 (02/2000), clauses 6.2.5.2.1 and 7.6.3.6 require the two
/// `dmvector` components to be interleaved with the coded components. The
/// coded vector is field-format, so its vertical predictor is divided by two
/// and the reconstructed value is doubled when stored back in both PMV slots.
#[cfg(test)]
pub(crate) fn consume_frame_dual_prime_motion(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    f_code: FrameMotionFCode,
    top_field_first: bool,
    pmv: &mut PmvState,
) -> Result<(FrameDualPrimeMotion, usize), DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_offset(&mut reader, bit_offset, base_offset)?;
    let motion = consume_frame_dual_prime_motion_from_reader(
        &mut reader,
        base_offset,
        f_code,
        top_field_first,
        pmv,
    )?;
    Ok((motion, reader.position()))
}

pub(crate) fn consume_frame_dual_prime_motion_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    top_field_first: bool,
    pmv: &mut PmvState,
) -> Result<FrameDualPrimeMotion, DecodeError> {
    let predictor = pmv.vector(MotionDirection::Forward, PRIMARY_VECTOR);

    let horizontal = read_motion_component(reader, base_offset, f_code.horizontal)?;
    let differential_horizontal = read_dmvector(reader, base_offset)?;
    let vertical = read_motion_component(reader, base_offset, f_code.vertical)?;
    let differential_vertical = read_dmvector(reader, base_offset)?;
    let same = MotionVector {
        horizontal: reconstruct_component(horizontal, f_code.horizontal, predictor.horizontal),
        vertical: reconstruct_component(
            vertical,
            f_code.vertical,
            predictor.vertical.div_euclid(2),
        ),
    };
    let differential = MotionVector {
        horizontal: differential_horizontal,
        vertical: differential_vertical,
    };
    let (top_multiplier, bottom_multiplier) = if top_field_first { (1, 3) } else { (3, 1) };
    let opposite_top = derive_frame_dual_prime_vector(same, differential, top_multiplier, -1);
    let opposite_bottom = derive_frame_dual_prime_vector(same, differential, bottom_multiplier, 1);

    let stored = MotionVector {
        horizontal: same.horizontal,
        vertical: same.vertical * 2,
    };
    pmv.vectors[MotionDirection::Forward.index()] = [stored; 2];
    Ok(FrameDualPrimeMotion {
        same,
        opposite_top,
        opposite_bottom,
    })
}

fn decode_frame_motion_vector(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    predictor: MotionVector,
) -> Result<MotionVector, DecodeError> {
    let horizontal = read_motion_component(reader, base_offset, f_code.horizontal)?;
    let vertical = read_motion_component(reader, base_offset, f_code.vertical)?;
    Ok(MotionVector {
        horizontal: reconstruct_component(horizontal, f_code.horizontal, predictor.horizontal),
        vertical: reconstruct_component(vertical, f_code.vertical, predictor.vertical),
    })
}

fn decode_frame_picture_field_motion_vector(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    predictor: MotionVector,
) -> Result<(MotionVector, MotionVector), DecodeError> {
    let horizontal = read_motion_component(reader, base_offset, f_code.horizontal)?;
    let vertical = read_motion_component(reader, base_offset, f_code.vertical)?;
    let horizontal = reconstruct_component(horizontal, f_code.horizontal, predictor.horizontal);
    let field_vertical =
        reconstruct_component(vertical, f_code.vertical, predictor.vertical.div_euclid(2));
    let vector = MotionVector {
        horizontal,
        vertical: field_vertical,
    };
    let stored = MotionVector {
        horizontal,
        vertical: field_vertical * 2,
    };
    Ok((vector, stored))
}

fn decode_field_picture_motion_vector(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: FrameMotionFCode,
    predictor: MotionVector,
) -> Result<MotionVector, DecodeError> {
    let horizontal = read_motion_component(reader, base_offset, f_code.horizontal)?;
    let vertical = read_motion_component(reader, base_offset, f_code.vertical)?;
    Ok(MotionVector {
        horizontal: reconstruct_component(horizontal, f_code.horizontal, predictor.horizontal),
        vertical: reconstruct_component(vertical, f_code.vertical, predictor.vertical),
    })
}

fn read_dmvector(reader: &mut BitReader<'_>, base_offset: u64) -> Result<i16, DecodeError> {
    if !read_bool(reader, base_offset, SyntaxContext::MotionVector)? {
        return Ok(0);
    }
    Ok(
        if read_bool(reader, base_offset, SyntaxContext::MotionVector)? {
            -1
        } else {
            1
        },
    )
}

const fn derive_field_dual_prime_vector(
    same: MotionVector,
    differential: MotionVector,
    destination: FieldParity,
) -> MotionVector {
    let parity_offset = match destination {
        FieldParity::Top => -1,
        FieldParity::Bottom => 1,
    };
    MotionVector {
        horizontal: round_half_away_from_zero(same.horizontal) + differential.horizontal,
        vertical: round_half_away_from_zero(same.vertical) + parity_offset + differential.vertical,
    }
}

const fn derive_frame_dual_prime_vector(
    same: MotionVector,
    differential: MotionVector,
    multiplier: i16,
    parity_offset: i16,
) -> MotionVector {
    MotionVector {
        horizontal: round_scaled_half_away_from_zero(same.horizontal, multiplier)
            + differential.horizontal,
        vertical: round_scaled_half_away_from_zero(same.vertical, multiplier)
            + parity_offset
            + differential.vertical,
    }
}

const fn round_scaled_half_away_from_zero(value: i16, multiplier: i16) -> i16 {
    let scaled = value * multiplier;
    round_half_away_from_zero(scaled)
}

const fn round_half_away_from_zero(value: i16) -> i16 {
    if value < 0 {
        (value - 1) / 2
    } else {
        (value + 1) / 2
    }
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn read_motion_component(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    f_code: u8,
) -> Result<CodedMotionComponent, DecodeError> {
    #[cfg(target_os = "espidf")]
    if reader.remaining() >= 16 {
        let window = reader.peek_u16_validated();
        if let Some((magnitude, code_bits)) = MOTION_CODE_LOOKUP.peek_primary_u16(window) {
            let residual_bits = if magnitude == 0 { 0 } else { f_code - 1 };
            let total_bits = code_bits + u8::from(magnitude != 0) + residual_bits;
            if total_bits <= 16 {
                reader.advance_validated(total_bits);
                if magnitude == 0 {
                    return Ok(CodedMotionComponent {
                        motion_code: 0,
                        residual: 0,
                    });
                }
                let negative = window & (0x8000_u16 >> code_bits) != 0;
                let magnitude = i8::try_from(magnitude).expect("Table B.10 magnitude fits i8");
                let residual = if residual_bits == 0 {
                    0
                } else {
                    let mask = (1_u16 << residual_bits) - 1;
                    (window >> (16 - total_bits)) & mask
                };
                return Ok(CodedMotionComponent {
                    motion_code: if negative { -magnitude } else { magnitude },
                    residual,
                });
            }
        }
    }

    let magnitude = read_motion_code_magnitude(reader, base_offset)?;
    let motion_code = if magnitude == 0 {
        0
    } else {
        let negative = read_bool(reader, base_offset, SyntaxContext::MotionVector)?;
        let magnitude = i8::try_from(magnitude).expect("Table B.10 magnitude fits i8");
        if negative { -magnitude } else { magnitude }
    };

    let residual_bits = f_code - 1;
    let residual = if motion_code == 0 || residual_bits == 0 {
        0
    } else {
        u16::try_from(read_bits(
            reader,
            residual_bits,
            base_offset,
            SyntaxContext::MotionVector,
        )?)
        .expect("motion residual is at most eight bits")
    };
    Ok(CodedMotionComponent {
        motion_code,
        residual,
    })
}

fn read_motion_code_magnitude(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<u8, DecodeError> {
    MOTION_CODE_LOOKUP
        .read(reader)
        .map_err(|error| match error {
            VlcReadError::EndOfInput {
                position,
                needed_bits,
                remaining_bits,
            } => IncompleteError {
                position: StreamPosition::from_relative_bits(base_offset, position),
                context: SyntaxContext::MotionVector,
                needed_bits: usize::from(needed_bits),
                remaining_bits,
            }
            .into(),
            VlcReadError::InvalidCode {
                position,
                examined_bits,
            } => MalformedError {
                position: StreamPosition::from_relative_bits(base_offset, position),
                context: SyntaxContext::MotionVector,
                kind: MalformedKind::InvalidVlc {
                    field: SyntaxField::MotionCode,
                    examined_bits,
                },
            }
            .into(),
        })
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn reconstruct_component(coded: CodedMotionComponent, f_code: u8, predictor: i16) -> i16 {
    let scale = 1_i32 << (f_code - 1);
    let magnitude = i32::from(coded.motion_code.unsigned_abs());
    let delta = if magnitude == 0 {
        0
    } else {
        let magnitude = (magnitude - 1) * scale + i32::from(coded.residual) + 1;
        if coded.motion_code < 0 {
            -magnitude
        } else {
            magnitude
        }
    };

    let low = -16 * scale;
    let high = 16 * scale - 1;
    let range = 32 * scale;
    let mut reconstructed = i32::from(predictor) + delta;
    if reconstructed < low {
        reconstructed += range;
    } else if reconstructed > high {
        reconstructed -= range;
    }
    i16::try_from(reconstructed).expect("f_code 1 through 9 fits an i16 PMV")
}

fn skip_to_offset(
    reader: &mut BitReader<'_>,
    mut bit_count: usize,
    base_offset: u64,
) -> Result<(), DecodeError> {
    if bit_count <= reader.remaining() {
        reader.advance_many_validated(bit_count);
        return Ok(());
    }

    // Preserve the original positional incomplete error for an invalid
    // caller-supplied offset. Valid decode paths take the constant-time branch
    // above instead of re-reading the prefix in 32-bit chunks.
    while bit_count != 0 {
        let chunk = u8::try_from(bit_count.min(32)).unwrap_or(32);
        read_bits(reader, chunk, base_offset, SyntaxContext::MotionVector)?;
        bit_count -= usize::from(chunk);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        CodedMotionComponent, FrameMotionFCode, FrameMotionType, FramePictureMotion,
        MOTION_CODE_LOOKUP, MOTION_CODE_TABLE, MotionDirection, MotionVector, PmvState,
        consume_concealment_motion_vector, consume_field_concealment_motion_vector,
        consume_field_dual_prime_motion, consume_field_picture_motion,
        consume_frame_dual_prime_motion, consume_frame_motion_vector, consume_frame_picture_motion,
        read_motion_component, reconstruct_component,
    };
    use crate::{
        BitReader, DecodeError, FieldParity, IncompleteError, MalformedError, MalformedKind,
        StartCode, StartCodeUnit, StreamPosition, SyntaxContext, vlc::assert_lookup_matches_scalar,
    };

    #[test]
    fn motion_code_lookup_matches_scalar_table_for_every_primary_prefix() {
        assert_lookup_matches_scalar(&MOTION_CODE_LOOKUP, MOTION_CODE_TABLE);
    }

    #[derive(Default)]
    struct FixtureBits {
        bytes: [u8; 8],
        bit_len: usize,
    }

    impl FixtureBits {
        fn push(&mut self, value: u32, width: u8) {
            for shift in (0..width).rev() {
                if ((value >> shift) & 1) != 0 {
                    self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
                }
                self.bit_len += 1;
            }
        }

        fn as_bytes(&self) -> &[u8] {
            &self.bytes[..self.bit_len.div_ceil(8)]
        }
    }

    // Independently transcribed H.262 (02/2000) Table B.10 magnitudes. This
    // fixture deliberately does not read the production VLC declaration.
    #[allow(clippy::unreadable_literal)]
    const LITERAL_CODES: &[(u32, u8)] = &[
        (0b1, 1),
        (0b01, 2),
        (0b001, 3),
        (0b0001, 4),
        (0b000011, 6),
        (0b0000101, 7),
        (0b0000100, 7),
        (0b0000011, 7),
        (0b000001011, 9),
        (0b000001010, 9),
        (0b000001001, 9),
        (0b0000010001, 10),
        (0b0000010000, 10),
        (0b0000001111, 10),
        (0b0000001110, 10),
        (0b0000001101, 10),
        (0b0000001100, 10),
    ];

    #[test]
    fn decodes_every_literal_motion_code_and_sign() {
        for (magnitude, &(code, width)) in LITERAL_CODES.iter().enumerate() {
            for negative in [false, true] {
                if magnitude == 0 && negative {
                    continue;
                }
                let mut bits = FixtureBits::default();
                bits.push(code, width);
                if magnitude != 0 {
                    bits.push(u32::from(negative), 1);
                }
                let mut reader = BitReader::new(bits.as_bytes());
                let decoded = read_motion_component(&mut reader, 100, 1)
                    .expect("independent Table B.10 code is valid");
                let signed = i8::try_from(magnitude).expect("fixture magnitude fits i8");
                assert_eq!(decoded.motion_code, if negative { -signed } else { signed });
                assert_eq!(decoded.residual, 0);
                assert_eq!(
                    reader.position(),
                    usize::from(width) + usize::from(magnitude != 0)
                );
            }
        }
    }

    #[test]
    fn reads_conditional_residuals_and_reconstructs_signed_differentials() {
        let mut positive = FixtureBits::default();
        positive.push(0b001, 3); // magnitude two
        positive.push(0, 1); // positive
        positive.push(0b11, 2); // f_code three residual
        let mut reader = BitReader::new(positive.as_bytes());
        let coded = read_motion_component(&mut reader, 0, 3).expect("complete component");
        assert_eq!(
            coded,
            CodedMotionComponent {
                motion_code: 2,
                residual: 3
            }
        );
        assert_eq!(reconstruct_component(coded, 3, 0), 8);

        let mut negative = FixtureBits::default();
        negative.push(0b001, 3);
        negative.push(1, 1);
        negative.push(0, 2);
        let mut reader = BitReader::new(negative.as_bytes());
        let coded = read_motion_component(&mut reader, 0, 3).expect("complete component");
        assert_eq!(reconstruct_component(coded, 3, 0), -5);
    }

    #[test]
    fn wraps_reconstructed_components_at_both_range_edges() {
        assert_eq!(
            reconstruct_component(
                CodedMotionComponent {
                    motion_code: 1,
                    residual: 0
                },
                1,
                15
            ),
            -16
        );
        assert_eq!(
            reconstruct_component(
                CodedMotionComponent {
                    motion_code: -1,
                    residual: 0
                },
                1,
                -16
            ),
            15
        );
    }

    #[test]
    fn concealment_marker_failure_does_not_commit_pmv_state() {
        let payload = [0b0101_0000]; // +1 horizontal, zero vertical, marker zero
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        pmv.update_frame(
            MotionDirection::Forward,
            MotionVector {
                horizontal: 7,
                vertical: -3,
            },
        );
        let original = pmv;
        assert_eq!(
            consume_concealment_motion_vector(
                unit,
                0,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                &mut pmv,
            ),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition {
                    byte_offset: 100,
                    bit_offset: 4
                },
                context: SyntaxContext::MotionVector,
                kind: MalformedKind::ExpectedMarkerBit,
            }))
        );
        assert_eq!(pmv, original);
    }

    #[test]
    fn concealment_vectors_commit_and_carry_the_forward_predictor() {
        // First vector is (+1, 0), then the second has two zero differentials.
        // Both independently transcribed marker bits are one.
        let payload = [0b0101_1111];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let f_code = FrameMotionFCode::new(1, 1).expect("usable f_code");
        let mut pmv = PmvState::default();

        let next = consume_concealment_motion_vector(unit, 0, f_code, &mut pmv)
            .expect("first concealment vector and marker are complete");
        assert_eq!(next, 5);
        assert_eq!(
            pmv.primary(MotionDirection::Forward),
            MotionVector {
                horizontal: 1,
                vertical: 0,
            }
        );

        let next = consume_concealment_motion_vector(unit, next, f_code, &mut pmv)
            .expect("second concealment vector and marker are complete");
        assert_eq!(next, 8);
        assert_eq!(
            pmv.primary(MotionDirection::Forward),
            MotionVector {
                horizontal: 1,
                vertical: 0,
            }
        );
    }

    #[test]
    fn field_concealment_vectors_consume_selectors_and_carry_field_pmv() {
        // First: top selector, (+1,0), marker. Second: bottom selector,
        // zero differentials, marker. The selector does not alter PMV carry.
        let payload = [0b0010_1111, 0b1100_0000];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let f_code = FrameMotionFCode::new(1, 1).expect("usable f_code");
        let mut pmv = PmvState::default();

        let next = consume_field_concealment_motion_vector(unit, 0, f_code, &mut pmv)
            .expect("first field concealment vector");
        assert_eq!(next, 6);
        assert_eq!(
            pmv.primary(MotionDirection::Forward),
            MotionVector {
                horizontal: 1,
                vertical: 0,
            }
        );

        let next = consume_field_concealment_motion_vector(unit, next, f_code, &mut pmv)
            .expect("second field concealment vector");
        assert_eq!(next, 10);
        assert_eq!(
            pmv.primary(MotionDirection::Forward),
            MotionVector {
                horizontal: 1,
                vertical: 0,
            }
        );
    }

    #[test]
    fn field_concealment_marker_failure_does_not_commit_pmv() {
        let payload = [0b0110_0000]; // top selector, zero vector, marker zero
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        pmv.update_frame(
            MotionDirection::Forward,
            MotionVector {
                horizontal: 3,
                vertical: -2,
            },
        );
        let original = pmv;

        assert_eq!(
            consume_field_concealment_motion_vector(
                unit,
                0,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                &mut pmv,
            ),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition {
                    byte_offset: 100,
                    bit_offset: 3,
                },
                context: SyntaxContext::MotionVector,
                kind: MalformedKind::ExpectedMarkerBit,
            }))
        );
        assert_eq!(pmv, original);
    }

    #[test]
    fn truncated_field_concealment_marker_reports_first_missing_bit() {
        let payload = [0b0000_0011]; // at bit 5: top selector and zero vector
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();

        assert_eq!(
            consume_field_concealment_motion_vector(
                unit,
                5,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                &mut pmv,
            ),
            Err(DecodeError::Incomplete(IncompleteError {
                position: StreamPosition::byte(101),
                context: SyntaxContext::MotionVector,
                needed_bits: 1,
                remaining_bits: 0,
            }))
        );
        assert_eq!(pmv, PmvState::default());
    }

    #[test]
    fn frame_vectors_keep_forward_and_backward_predictors_independent() {
        // Forward is (+1, 0), followed by backward (-1, 0).
        let payload = [0b0101_0111];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let f_code = FrameMotionFCode::new(1, 1).expect("usable f_code");
        let mut pmv = PmvState::default();

        let (forward, next) =
            consume_frame_motion_vector(unit, 0, MotionDirection::Forward, f_code, &mut pmv)
                .expect("complete forward vector");
        let (backward, next) =
            consume_frame_motion_vector(unit, next, MotionDirection::Backward, f_code, &mut pmv)
                .expect("complete backward vector");

        assert_eq!(next, 8);
        assert_eq!(
            forward,
            MotionVector {
                horizontal: 1,
                vertical: 0
            }
        );
        assert_eq!(
            backward,
            MotionVector {
                horizontal: -1,
                vertical: 0
            }
        );
        assert_eq!(pmv.primary(MotionDirection::Forward), forward);
        assert_eq!(pmv.primary(MotionDirection::Backward), backward);
    }

    #[test]
    fn truncated_second_component_does_not_commit_selected_direction() {
        // Establish independent predictors, then provide a complete +1
        // horizontal differential and an incomplete vertical VLC.
        let payload = [0b0101_0111, 0b0100_0000];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let f_code = FrameMotionFCode::new(1, 1).expect("usable f_code");
        let mut pmv = PmvState::default();
        let (_, next) =
            consume_frame_motion_vector(unit, 0, MotionDirection::Forward, f_code, &mut pmv)
                .expect("complete forward vector");
        let (_, next) =
            consume_frame_motion_vector(unit, next, MotionDirection::Backward, f_code, &mut pmv)
                .expect("complete backward vector");
        let original = pmv;

        assert_eq!(
            consume_frame_motion_vector(unit, next, MotionDirection::Backward, f_code, &mut pmv,),
            Err(DecodeError::Incomplete(IncompleteError {
                position: StreamPosition {
                    byte_offset: 101,
                    bit_offset: 3,
                },
                context: SyntaxContext::MotionVector,
                needed_bits: 7,
                remaining_bits: 5,
            }))
        );
        assert_eq!(pmv, original);
    }

    #[test]
    fn truncated_residual_does_not_commit_pmv_state() {
        let payload = [0b0100_0000]; // +1 horizontal with only five residual bits left
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        let original = pmv;
        assert!(matches!(
            consume_concealment_motion_vector(
                unit,
                0,
                FrameMotionFCode::new(9, 1).expect("usable f_code"),
                &mut pmv,
            ),
            Err(DecodeError::Incomplete(_))
        ));
        assert_eq!(pmv, original);
    }

    #[test]
    fn field_vectors_use_floor_vertical_predictors_and_commit_both_slots() {
        // Each field vector is: field_select, zero horizontal, zero vertical.
        // The primary PMV starts at -1 frame half-sample, so floor(-1/2) is
        // -1 field half-sample and the stored PMV becomes -2.
        let payload = [0b0111_1100];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        pmv.vectors[MotionDirection::Forward.index()] = [
            MotionVector {
                horizontal: 0,
                vertical: -1,
            },
            MotionVector::default(),
        ];

        let (motion, next) = consume_frame_picture_motion(
            unit,
            0,
            MotionDirection::Forward,
            FrameMotionFCode::new(1, 1).expect("usable f_code"),
            FrameMotionType::Field,
            &mut pmv,
        )
        .expect("two complete field vectors");

        assert_eq!(next, 6);
        assert_eq!(
            motion,
            FramePictureMotion::Field([
                super::SelectedFieldMotion {
                    field: FieldParity::Top,
                    vector: MotionVector {
                        horizontal: 0,
                        vertical: -1,
                    },
                },
                super::SelectedFieldMotion {
                    field: FieldParity::Bottom,
                    vector: MotionVector::default(),
                },
            ])
        );
        assert_eq!(pmv.vectors[0][0].vertical, -2);
        assert_eq!(pmv.vectors[0][1].vertical, 0);
    }

    #[test]
    fn field_picture_vertical_predictors_remain_in_field_units() {
        // First selected-field vector is (0,+1). The next selected-field
        // vector has zero differentials and must inherit +1 without the
        // frame-picture divide/store scaling rule from clause 7.6.3.1.
        let payload = [0b0101_0011];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let f_code = FrameMotionFCode::new(1, 1).expect("usable f_code");
        let mut pmv = PmvState::default();

        let (first, next) = consume_field_picture_motion(
            unit,
            0,
            MotionDirection::Forward,
            f_code,
            false,
            &mut pmv,
        )
        .expect("first field-picture vector");
        let (second, next) = consume_field_picture_motion(
            unit,
            next,
            MotionDirection::Forward,
            f_code,
            false,
            &mut pmv,
        )
        .expect("second field-picture vector");

        assert_eq!(next, 8);
        for syntax in [first, second] {
            let super::FieldPictureMotionVectors::Field(vector) = syntax.vectors else {
                panic!("fixture uses one field vector")
            };
            assert_eq!(vector.vector.vertical, 1);
        }
        assert_eq!(pmv.primary(MotionDirection::Forward).vertical, 1);
    }

    #[test]
    fn dual_prime_decodes_literal_dmvectors_and_signed_rounding() {
        let mut bits = FixtureBits::default();
        bits.push(0b0001, 4); // horizontal magnitude 3, Table B.10
        bits.push(0, 1); // positive
        bits.push(0b10, 2); // dmvector horizontal +1, Table B.11
        bits.push(0b0001, 4); // vertical magnitude 3, Table B.10
        bits.push(1, 1); // negative
        bits.push(0b11, 2); // dmvector vertical -1, Table B.11
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: bits.as_bytes(),
        };
        let mut pmv = PmvState::default();

        let (motion, next) = consume_field_dual_prime_motion(
            unit,
            0,
            FrameMotionFCode::new(1, 1).expect("usable f_code"),
            FieldParity::Top,
            &mut pmv,
        )
        .expect("complete dual-prime vector syntax");

        assert_eq!(next, 14);
        assert_eq!(
            motion.same,
            MotionVector {
                horizontal: 3,
                vertical: -3,
            }
        );
        assert_eq!(
            motion.opposite,
            MotionVector {
                horizontal: 3,
                vertical: -4,
            }
        );
        assert_eq!(pmv.vectors[0], [motion.same; 2]);
    }

    #[test]
    fn frame_dual_prime_uses_top_field_first_multipliers_and_field_pmv_units() {
        let mut bits = FixtureBits::default();
        bits.push(0b0001, 4); // horizontal magnitude 3, Table B.10
        bits.push(0, 1); // positive
        bits.push(0b10, 2); // dmvector horizontal +1, Table B.11
        bits.push(0b0001, 4); // vertical magnitude 3, Table B.10
        bits.push(1, 1); // negative
        bits.push(0b11, 2); // dmvector vertical -1, Table B.11
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: bits.as_bytes(),
        };

        for (top_field_first, expected_top, expected_bottom) in [
            (
                true,
                MotionVector {
                    horizontal: 3,
                    vertical: -4,
                },
                MotionVector {
                    horizontal: 6,
                    vertical: -5,
                },
            ),
            (
                false,
                MotionVector {
                    horizontal: 6,
                    vertical: -7,
                },
                MotionVector {
                    horizontal: 3,
                    vertical: -2,
                },
            ),
        ] {
            let mut pmv = PmvState::default();
            let (motion, next) = consume_frame_dual_prime_motion(
                unit,
                0,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                top_field_first,
                &mut pmv,
            )
            .expect("complete frame dual-prime vector syntax");

            assert_eq!(next, 14);
            assert_eq!(
                motion.same,
                MotionVector {
                    horizontal: 3,
                    vertical: -3,
                }
            );
            assert_eq!(motion.opposite_top, expected_top);
            assert_eq!(motion.opposite_bottom, expected_bottom);
            assert_eq!(
                pmv.vectors[0],
                [MotionVector {
                    horizontal: 3,
                    vertical: -6,
                }; 2]
            );
        }
    }

    #[test]
    fn truncated_frame_dual_prime_dmvector_does_not_commit_pmv_state() {
        // At bit 4: horizontal zero, horizontal dmvector zero, vertical zero,
        // then only the prefix of the vertical dmvector.
        let payload = [0b0000_1011];
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        pmv.update_frame(
            MotionDirection::Forward,
            MotionVector {
                horizontal: 4,
                vertical: -6,
            },
        );
        let original = pmv;

        assert_eq!(
            consume_frame_dual_prime_motion(
                unit,
                4,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                true,
                &mut pmv,
            ),
            Err(DecodeError::Incomplete(IncompleteError {
                position: StreamPosition::byte(101),
                context: SyntaxContext::MotionVector,
                needed_bits: 1,
                remaining_bits: 0,
            }))
        );
        assert_eq!(pmv, original);
    }

    #[test]
    fn truncated_dmvector_does_not_commit_pmv_state() {
        let payload = [0b0000_0011]; // at bit 6: motion_code zero, dmvector prefix one
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let mut pmv = PmvState::default();
        pmv.update_frame(
            MotionDirection::Forward,
            MotionVector {
                horizontal: 4,
                vertical: -5,
            },
        );
        let original = pmv;

        assert_eq!(
            consume_field_dual_prime_motion(
                unit,
                6,
                FrameMotionFCode::new(1, 1).expect("usable f_code"),
                FieldParity::Bottom,
                &mut pmv,
            ),
            Err(DecodeError::Incomplete(IncompleteError {
                position: StreamPosition::byte(101),
                context: SyntaxContext::MotionVector,
                needed_bits: 1,
                remaining_bits: 0,
            }))
        );
        assert_eq!(pmv, original);
    }
}
