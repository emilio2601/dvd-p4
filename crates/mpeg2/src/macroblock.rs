//! Progressive slice and macroblock syntax from ITU-T H.262
//! (02/2000), clauses 6.2.5, 6.3.17, 7.2.1, and Annex B Tables B.1–B.2.

use crate::{
    BitReader, DecodeError, IncompleteError, MalformedError, MalformedKind, SequenceParameters,
    SliceHeader, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField, VlcEntry, VlcReadError,
    VlcTable,
    reconstruction::LumaDctType,
    sequence::{read_bool, read_u8},
    vlc::VlcLookup,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AddressCode {
    Increment(u8),
    Escape,
}

const ADDRESS_CODES: &[VlcEntry<AddressCode>] = &[
    VlcEntry::new(0b1, 1, AddressCode::Increment(1)),
    VlcEntry::new(0b011, 3, AddressCode::Increment(2)),
    VlcEntry::new(0b010, 3, AddressCode::Increment(3)),
    VlcEntry::new(0b0011, 4, AddressCode::Increment(4)),
    VlcEntry::new(0b0010, 4, AddressCode::Increment(5)),
    VlcEntry::new(0b00011, 5, AddressCode::Increment(6)),
    VlcEntry::new(0b00010, 5, AddressCode::Increment(7)),
    VlcEntry::new(0b000_0111, 7, AddressCode::Increment(8)),
    VlcEntry::new(0b000_0110, 7, AddressCode::Increment(9)),
    VlcEntry::new(0b0000_1011, 8, AddressCode::Increment(10)),
    VlcEntry::new(0b0000_1010, 8, AddressCode::Increment(11)),
    VlcEntry::new(0b0000_1001, 8, AddressCode::Increment(12)),
    VlcEntry::new(0b0000_1000, 8, AddressCode::Increment(13)),
    VlcEntry::new(0b0000_0111, 8, AddressCode::Increment(14)),
    VlcEntry::new(0b0000_0110, 8, AddressCode::Increment(15)),
    VlcEntry::new(0b00_0001_0111, 10, AddressCode::Increment(16)),
    VlcEntry::new(0b00_0001_0110, 10, AddressCode::Increment(17)),
    VlcEntry::new(0b00_0001_0101, 10, AddressCode::Increment(18)),
    VlcEntry::new(0b00_0001_0100, 10, AddressCode::Increment(19)),
    VlcEntry::new(0b00_0001_0011, 10, AddressCode::Increment(20)),
    VlcEntry::new(0b00_0001_0010, 10, AddressCode::Increment(21)),
    VlcEntry::new(0b000_0010_0011, 11, AddressCode::Increment(22)),
    VlcEntry::new(0b000_0010_0010, 11, AddressCode::Increment(23)),
    VlcEntry::new(0b000_0010_0001, 11, AddressCode::Increment(24)),
    VlcEntry::new(0b000_0010_0000, 11, AddressCode::Increment(25)),
    VlcEntry::new(0b000_0001_1111, 11, AddressCode::Increment(26)),
    VlcEntry::new(0b000_0001_1110, 11, AddressCode::Increment(27)),
    VlcEntry::new(0b000_0001_1101, 11, AddressCode::Increment(28)),
    VlcEntry::new(0b000_0001_1100, 11, AddressCode::Increment(29)),
    VlcEntry::new(0b000_0001_1011, 11, AddressCode::Increment(30)),
    VlcEntry::new(0b000_0001_1010, 11, AddressCode::Increment(31)),
    VlcEntry::new(0b000_0001_1001, 11, AddressCode::Increment(32)),
    VlcEntry::new(0b000_0001_1000, 11, AddressCode::Increment(33)),
    VlcEntry::new(0b000_0000_1000, 11, AddressCode::Escape),
];

const ADDRESS_TABLE: VlcTable<'static, AddressCode> = match VlcTable::new(ADDRESS_CODES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.1 declaration must be prefix-free"),
};

#[cfg_attr(feature = "esp32p4-hot-tables", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-hot-tables", unsafe(link_section = ".dram1"))]
static ADDRESS_LOOKUP: VlcLookup<'static, AddressCode, 2048> =
    match VlcLookup::new::<2048>(ADDRESS_TABLE, 11) {
        Some(lookup) => lookup,
        None => panic!("Table B.1 must fit its eleven-bit primary lookup"),
    };

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IntraMode {
    Intra,
    IntraQuant,
}

const INTRA_MODES: &[VlcEntry<IntraMode>] = &[
    VlcEntry::new(0b1, 1, IntraMode::Intra),
    VlcEntry::new(0b01, 2, IntraMode::IntraQuant),
];

const INTRA_MODE_TABLE: VlcTable<'static, IntraMode> = match VlcTable::new(INTRA_MODES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.2 declaration must be prefix-free"),
};

#[cfg_attr(feature = "esp32p4-hot-tables", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-hot-tables", unsafe(link_section = ".dram1"))]
static INTRA_MODE_LOOKUP: VlcLookup<'static, IntraMode, 4> =
    match VlcLookup::new::<4>(INTRA_MODE_TABLE, 2) {
        Some(lookup) => lookup,
        None => panic!("Table B.2 must fit its two-bit primary lookup"),
    };

/// First supported intra macroblock fields before its six block payloads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraMacroblockHeader {
    /// Absolute position of the address-increment VLC.
    pub position: StreamPosition,
    /// Address increment including any preceding escape codes.
    pub address_increment: u16,
    /// Absolute raster-scan macroblock address.
    pub address: u16,
    /// Horizontal macroblock column.
    pub column: u16,
    /// Effective quantizer scale code for this macroblock.
    pub quantizer_scale_code: u8,
    /// Whether macroblock type carried a replacement quantizer scale code.
    pub quantizer_updated: bool,
    /// Frame- or field-organised luma transform placement.
    pub(crate) dct_type: LumaDctType,
    /// Payload-relative bit position of the first luma block.
    pub block_bit_offset: usize,
}

/// Slice state immediately after parsing its first intra macroblock header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraSliceStart {
    /// First macroblock fields.
    pub macroblock: IntraMacroblockHeader,
    /// Macroblocks per coded row.
    pub macroblock_width: u16,
    /// Slice macroblock row.
    pub macroblock_row: u16,
    /// Previous macroblock address for decoding the next address increment.
    pub previous_macroblock_address: u16,
    /// Y, Cb, and Cr DC predictors reset at the slice boundary.
    pub dc_predictors: [i16; 3],
}

/// Initializes progressive intra slice state and parses its first macroblock
/// header, stopping before block coefficient syntax.
///
/// # Errors
///
/// Returns positional incomplete or malformed errors for a truncated/invalid
/// address VLC, an address outside the slice row, an invalid I-picture mode, or
/// a zero macroblock quantizer scale code.
pub fn parse_intra_slice_start(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    sequence: SequenceParameters,
) -> Result<IntraSliceStart, DecodeError> {
    let macroblock_height = if sequence.progressive_sequence {
        sequence.height.div_ceil(16)
    } else {
        sequence.height.div_ceil(32) * 2
    };
    parse_intra_slice_start_with_dimensions_and_dct(
        unit,
        slice,
        sequence.width.div_ceil(16),
        macroblock_height,
        false,
    )
}

pub(crate) fn parse_intra_slice_start_for_picture(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    sequence: SequenceParameters,
    picture_structure: crate::PictureStructure,
    dct_type_present: bool,
) -> Result<IntraSliceStart, DecodeError> {
    let macroblock_height = match picture_structure {
        crate::PictureStructure::TopField | crate::PictureStructure::BottomField => {
            sequence.height.div_ceil(32)
        }
        crate::PictureStructure::Frame if sequence.progressive_sequence => {
            sequence.height.div_ceil(16)
        }
        crate::PictureStructure::Frame => sequence.height.div_ceil(32) * 2,
    };
    parse_intra_slice_start_with_dimensions_and_dct(
        unit,
        slice,
        sequence.width.div_ceil(16),
        macroblock_height,
        dct_type_present,
    )
}

pub(crate) fn parse_intra_slice_start_with_dimensions(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    macroblock_width: u16,
    macroblock_height: u16,
) -> Result<IntraSliceStart, DecodeError> {
    parse_intra_slice_start_with_dimensions_and_dct(
        unit,
        slice,
        macroblock_width,
        macroblock_height,
        false,
    )
}

fn parse_intra_slice_start_with_dimensions_and_dct(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    macroblock_width: u16,
    macroblock_height: u16,
    dct_type_present: bool,
) -> Result<IntraSliceStart, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    if slice.position != StreamPosition::byte(base_offset) {
        return Err(MalformedError {
            position: StreamPosition::byte(base_offset),
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::MismatchedPayloadOffset {
                expected: slice.position.byte_offset,
                actual: base_offset,
            },
        }
        .into());
    }

    if slice.macroblock_row >= macroblock_height {
        return Err(address_range_error(
            slice.position,
            0,
            u32::from(macroblock_height.saturating_sub(1)),
            u32::from(slice.macroblock_row),
            SyntaxField::MacroblockAddress,
        ));
    }

    let mut reader = BitReader::new(unit.payload);
    skip_to_macroblock(&mut reader, slice.macroblock_bit_offset, base_offset)?;
    let position = StreamPosition::from_relative_bits(base_offset, reader.position());
    let address_increment = read_address_increment(&mut reader, base_offset, macroblock_width)?;
    let column = address_increment - 1;
    let row_start = u32::from(slice.macroblock_row) * u32::from(macroblock_width);
    let address = row_start + u32::from(column);
    let Ok(address) = u16::try_from(address) else {
        return Err(address_range_error(
            position,
            row_start,
            row_start + u32::from(macroblock_width) - 1,
            address,
            SyntaxField::MacroblockAddress,
        ));
    };

    let (quantizer_scale_code, quantizer_updated, dct_type) = read_intra_mode(
        &mut reader,
        base_offset,
        slice.quantizer_scale_code,
        dct_type_present,
    )?;

    Ok(IntraSliceStart {
        macroblock: IntraMacroblockHeader {
            position,
            address_increment,
            address,
            column,
            quantizer_scale_code,
            quantizer_updated,
            dct_type,
            block_bit_offset: reader.position(),
        },
        macroblock_width,
        macroblock_row: slice.macroblock_row,
        previous_macroblock_address: address,
        dc_predictors: [128; 3],
    })
}

pub(crate) fn parse_next_intra_macroblock_from_reader(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    previous_macroblock_address: u16,
    quantizer_scale_code: u8,
    macroblock_width: u16,
    macroblock_row: u16,
    dct_type_present: bool,
) -> Result<IntraMacroblockHeader, DecodeError> {
    let position = StreamPosition::from_relative_bits(base_offset, reader.position());
    let address_increment = read_address_increment(reader, base_offset, macroblock_width)?;
    if address_increment != 1 {
        return Err(address_range_error(
            position,
            1,
            1,
            u32::from(address_increment),
            SyntaxField::MacroblockAddressIncrement,
        ));
    }

    let address = u32::from(previous_macroblock_address) + u32::from(address_increment);
    let row_start = u32::from(macroblock_row) * u32::from(macroblock_width);
    let row_end = row_start + u32::from(macroblock_width) - 1;
    if !(row_start..=row_end).contains(&address) {
        return Err(address_range_error(
            position,
            row_start,
            row_end,
            address,
            SyntaxField::MacroblockAddress,
        ));
    }
    let address = u16::try_from(address).map_err(|_| {
        address_range_error(
            position,
            row_start,
            row_end,
            address,
            SyntaxField::MacroblockAddress,
        )
    })?;
    let (quantizer_scale_code, quantizer_updated, dct_type) =
        read_intra_mode(reader, base_offset, quantizer_scale_code, dct_type_present)?;

    Ok(IntraMacroblockHeader {
        position,
        address_increment,
        address,
        column: address % macroblock_width,
        quantizer_scale_code,
        quantizer_updated,
        dct_type,
        block_bit_offset: reader.position(),
    })
}

fn read_intra_mode(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    quantizer_scale_code: u8,
    dct_type_present: bool,
) -> Result<(u8, bool, LumaDctType), DecodeError> {
    let mode = read_vlc_lookup(
        reader,
        base_offset,
        SyntaxField::MacroblockType,
        &INTRA_MODE_LOOKUP,
    )?;
    let dct_type = if dct_type_present && read_bool(reader, base_offset, SyntaxContext::Macroblock)?
    {
        LumaDctType::Field
    } else {
        LumaDctType::Frame
    };
    let quantizer_updated = mode == IntraMode::IntraQuant;
    if !quantizer_updated {
        return Ok((quantizer_scale_code, false, dct_type));
    }

    let relative_bits = reader.position();
    let value = read_u8(reader, 5, base_offset, SyntaxContext::Macroblock)?;
    if value == 0 {
        return Err(MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, relative_bits),
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerScaleCode,
            },
        }
        .into());
    }
    Ok((value, true, dct_type))
}

#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
pub(crate) fn read_address_increment(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    macroblock_width: u16,
) -> Result<u16, DecodeError> {
    let mut increment = 0_u16;
    loop {
        match read_vlc_lookup(
            reader,
            base_offset,
            SyntaxField::MacroblockAddressIncrement,
            &ADDRESS_LOOKUP,
        )? {
            AddressCode::Escape => increment = increment.saturating_add(33),
            AddressCode::Increment(value) => {
                increment = increment.saturating_add(u16::from(value));
                break;
            }
        }
        if increment >= macroblock_width {
            return Err(address_range_error(
                StreamPosition::from_relative_bits(base_offset, reader.position()),
                1,
                u32::from(macroblock_width),
                u32::from(increment),
                SyntaxField::MacroblockAddressIncrement,
            ));
        }
    }
    if increment > macroblock_width {
        return Err(address_range_error(
            StreamPosition::from_relative_bits(base_offset, reader.position()),
            1,
            u32::from(macroblock_width),
            u32::from(increment),
            SyntaxField::MacroblockAddressIncrement,
        ));
    }
    Ok(increment)
}

#[cfg(test)]
pub(crate) fn read_vlc<T: Copy>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    field: SyntaxField,
    entries: &[VlcEntry<T>],
) -> Result<T, DecodeError> {
    let Ok(table) = VlcTable::new(entries) else {
        return Err(MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, reader.position()),
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::InvalidVlc {
                field,
                examined_bits: 0,
            },
        }
        .into());
    };
    map_vlc_error(table.read(reader), base_offset, field)
}

#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
pub(crate) fn read_vlc_lookup<T: Copy, const N: usize>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    field: SyntaxField,
    lookup: &VlcLookup<'_, T, N>,
) -> Result<T, DecodeError> {
    map_vlc_error(lookup.read(reader), base_offset, field)
}

fn map_vlc_error<T>(
    result: Result<T, VlcReadError>,
    base_offset: u64,
    field: SyntaxField,
) -> Result<T, DecodeError> {
    result.map_err(|error| match error {
        VlcReadError::EndOfInput {
            position,
            needed_bits,
            remaining_bits,
        } => IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Macroblock,
            needed_bits: usize::from(needed_bits),
            remaining_bits,
        }
        .into(),
        VlcReadError::InvalidCode {
            position,
            examined_bits,
        } => MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::InvalidVlc {
                field,
                examined_bits,
            },
        }
        .into(),
    })
}

pub(crate) fn skip_to_macroblock(
    reader: &mut BitReader<'_>,
    mut bit_count: usize,
    base_offset: u64,
) -> Result<(), DecodeError> {
    if bit_count <= reader.remaining() {
        reader.advance_many_validated(bit_count);
        return Ok(());
    }

    while bit_count != 0 {
        let chunk = u8::try_from(bit_count.min(32)).unwrap_or(32);
        if reader.skip_bits(chunk).is_err() {
            return Err(IncompleteError {
                position: StreamPosition::from_relative_bits(base_offset, reader.position()),
                context: SyntaxContext::Macroblock,
                needed_bits: bit_count,
                remaining_bits: reader.remaining(),
            }
            .into());
        }
        bit_count -= usize::from(chunk);
    }
    Ok(())
}

pub(crate) fn address_range_error(
    position: StreamPosition,
    minimum: u32,
    maximum: u32,
    actual: u32,
    field: SyntaxField,
) -> DecodeError {
    MalformedError {
        position,
        context: SyntaxContext::Macroblock,
        kind: MalformedKind::ValueOutOfRange {
            field,
            minimum,
            maximum,
            actual,
        },
    }
    .into()
}

#[cfg(test)]
mod lookup_tests {
    use super::{ADDRESS_LOOKUP, ADDRESS_TABLE, INTRA_MODE_LOOKUP, INTRA_MODE_TABLE};
    use crate::vlc::assert_lookup_matches_scalar;

    #[test]
    fn macroblock_lookups_match_scalar_tables_for_every_primary_prefix() {
        assert_lookup_matches_scalar(&ADDRESS_LOOKUP, ADDRESS_TABLE);
        assert_lookup_matches_scalar(&INTRA_MODE_LOOKUP, INTRA_MODE_TABLE);
    }
}
