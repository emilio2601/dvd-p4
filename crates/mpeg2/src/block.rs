//! Intra and non-intra block decoding from ITU-T H.262 (02/2000), second edition,
//! clauses 6.2.6, 7.2.2, and 7.3, Table 7-3, Figures 7-2 and 7-3, and
//! Annex B Tables B.14 to B.16.

use crate::{
    BitReader, CoefficientScan, DecodeError, DecodeProfileEvent, DecodeProfileStage,
    DecodeProfiler, IncompleteError, IntraDcCoefficient, IntraDcComponent, IntraVlcFormat,
    MalformedError, MalformedKind, NoopDecodeProfiler, PictureBlockCodingOptions, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, VlcEntry, VlcReadError, VlcTable,
    dc::decode_intra_dc_block_with_precision_from_reader_profiled, sequence::read_bits,
    vlc::TwoLevelVlcLookup,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AcCode {
    EndOfBlock,
    Escape,
    RunLevel { run: u8, level: u8 },
}

const fn run_level(run: u8, level: u8) -> AcCode {
    AcCode::RunLevel { run, level }
}

const DEFAULT_AC_CODES: &[VlcEntry<AcCode>] = &[
    VlcEntry::new(0b10, 2, AcCode::EndOfBlock),
    VlcEntry::new(0b11, 2, run_level(0, 1)),
    VlcEntry::new(0b011, 3, run_level(1, 1)),
    VlcEntry::new(0b0100, 4, run_level(0, 2)),
    VlcEntry::new(0b0101, 4, run_level(2, 1)),
    VlcEntry::new(0b0_0101, 5, run_level(0, 3)),
    VlcEntry::new(0b0_0111, 5, run_level(3, 1)),
    VlcEntry::new(0b0_0110, 5, run_level(4, 1)),
    VlcEntry::new(0b00_0110, 6, run_level(1, 2)),
    VlcEntry::new(0b00_0111, 6, run_level(5, 1)),
    VlcEntry::new(0b00_0101, 6, run_level(6, 1)),
    VlcEntry::new(0b00_0100, 6, run_level(7, 1)),
    VlcEntry::new(0b000_0110, 7, run_level(0, 4)),
    VlcEntry::new(0b000_0100, 7, run_level(2, 2)),
    VlcEntry::new(0b000_0111, 7, run_level(8, 1)),
    VlcEntry::new(0b000_0101, 7, run_level(9, 1)),
    VlcEntry::new(0b00_0001, 6, AcCode::Escape),
    VlcEntry::new(0b0010_0110, 8, run_level(0, 5)),
    VlcEntry::new(0b0010_0001, 8, run_level(0, 6)),
    VlcEntry::new(0b0010_0101, 8, run_level(1, 3)),
    VlcEntry::new(0b0010_0100, 8, run_level(3, 2)),
    VlcEntry::new(0b0010_0111, 8, run_level(10, 1)),
    VlcEntry::new(0b0010_0011, 8, run_level(11, 1)),
    VlcEntry::new(0b0010_0010, 8, run_level(12, 1)),
    VlcEntry::new(0b0010_0000, 8, run_level(13, 1)),
    VlcEntry::new(0b00_0000_1010, 10, run_level(0, 7)),
    VlcEntry::new(0b00_0000_1100, 10, run_level(1, 4)),
    VlcEntry::new(0b00_0000_1011, 10, run_level(2, 3)),
    VlcEntry::new(0b00_0000_1111, 10, run_level(4, 2)),
    VlcEntry::new(0b00_0000_1001, 10, run_level(5, 2)),
    VlcEntry::new(0b00_0000_1110, 10, run_level(14, 1)),
    VlcEntry::new(0b00_0000_1101, 10, run_level(15, 1)),
    VlcEntry::new(0b00_0000_1000, 10, run_level(16, 1)),
    VlcEntry::new(0b0000_0001_1101, 12, run_level(0, 8)),
    VlcEntry::new(0b0000_0001_1000, 12, run_level(0, 9)),
    VlcEntry::new(0b0000_0001_0011, 12, run_level(0, 10)),
    VlcEntry::new(0b0000_0001_0000, 12, run_level(0, 11)),
    VlcEntry::new(0b0000_0001_1011, 12, run_level(1, 5)),
    VlcEntry::new(0b0000_0001_0100, 12, run_level(2, 4)),
    VlcEntry::new(0b0000_0001_1100, 12, run_level(3, 3)),
    VlcEntry::new(0b0000_0001_0010, 12, run_level(4, 3)),
    VlcEntry::new(0b0000_0001_1110, 12, run_level(6, 2)),
    VlcEntry::new(0b0000_0001_0101, 12, run_level(7, 2)),
    VlcEntry::new(0b0000_0001_0001, 12, run_level(8, 2)),
    VlcEntry::new(0b0000_0001_1111, 12, run_level(17, 1)),
    VlcEntry::new(0b0000_0001_1010, 12, run_level(18, 1)),
    VlcEntry::new(0b0000_0001_1001, 12, run_level(19, 1)),
    VlcEntry::new(0b0000_0001_0111, 12, run_level(20, 1)),
    VlcEntry::new(0b0000_0001_0110, 12, run_level(21, 1)),
    VlcEntry::new(0b0_0000_0001_1010, 13, run_level(0, 12)),
    VlcEntry::new(0b0_0000_0001_1001, 13, run_level(0, 13)),
    VlcEntry::new(0b0_0000_0001_1000, 13, run_level(0, 14)),
    VlcEntry::new(0b0_0000_0001_0111, 13, run_level(0, 15)),
    VlcEntry::new(0b0_0000_0001_0110, 13, run_level(1, 6)),
    VlcEntry::new(0b0_0000_0001_0101, 13, run_level(1, 7)),
    VlcEntry::new(0b0_0000_0001_0100, 13, run_level(2, 5)),
    VlcEntry::new(0b0_0000_0001_0011, 13, run_level(3, 4)),
    VlcEntry::new(0b0_0000_0001_0010, 13, run_level(5, 3)),
    VlcEntry::new(0b0_0000_0001_0001, 13, run_level(9, 2)),
    VlcEntry::new(0b0_0000_0001_0000, 13, run_level(10, 2)),
    VlcEntry::new(0b0_0000_0001_1111, 13, run_level(22, 1)),
    VlcEntry::new(0b0_0000_0001_1110, 13, run_level(23, 1)),
    VlcEntry::new(0b0_0000_0001_1101, 13, run_level(24, 1)),
    VlcEntry::new(0b0_0000_0001_1100, 13, run_level(25, 1)),
    VlcEntry::new(0b0_0000_0001_1011, 13, run_level(26, 1)),
    VlcEntry::new(0b00_0000_0001_1111, 14, run_level(0, 16)),
    VlcEntry::new(0b00_0000_0001_1110, 14, run_level(0, 17)),
    VlcEntry::new(0b00_0000_0001_1101, 14, run_level(0, 18)),
    VlcEntry::new(0b00_0000_0001_1100, 14, run_level(0, 19)),
    VlcEntry::new(0b00_0000_0001_1011, 14, run_level(0, 20)),
    VlcEntry::new(0b00_0000_0001_1010, 14, run_level(0, 21)),
    VlcEntry::new(0b00_0000_0001_1001, 14, run_level(0, 22)),
    VlcEntry::new(0b00_0000_0001_1000, 14, run_level(0, 23)),
    VlcEntry::new(0b00_0000_0001_0111, 14, run_level(0, 24)),
    VlcEntry::new(0b00_0000_0001_0110, 14, run_level(0, 25)),
    VlcEntry::new(0b00_0000_0001_0101, 14, run_level(0, 26)),
    VlcEntry::new(0b00_0000_0001_0100, 14, run_level(0, 27)),
    VlcEntry::new(0b00_0000_0001_0011, 14, run_level(0, 28)),
    VlcEntry::new(0b00_0000_0001_0010, 14, run_level(0, 29)),
    VlcEntry::new(0b00_0000_0001_0001, 14, run_level(0, 30)),
    VlcEntry::new(0b00_0000_0001_0000, 14, run_level(0, 31)),
    VlcEntry::new(0b000_0000_0001_1000, 15, run_level(0, 32)),
    VlcEntry::new(0b000_0000_0001_0111, 15, run_level(0, 33)),
    VlcEntry::new(0b000_0000_0001_0110, 15, run_level(0, 34)),
    VlcEntry::new(0b000_0000_0001_0101, 15, run_level(0, 35)),
    VlcEntry::new(0b000_0000_0001_0100, 15, run_level(0, 36)),
    VlcEntry::new(0b000_0000_0001_0011, 15, run_level(0, 37)),
    VlcEntry::new(0b000_0000_0001_0010, 15, run_level(0, 38)),
    VlcEntry::new(0b000_0000_0001_0001, 15, run_level(0, 39)),
    VlcEntry::new(0b000_0000_0001_0000, 15, run_level(0, 40)),
    VlcEntry::new(0b000_0000_0001_1111, 15, run_level(1, 8)),
    VlcEntry::new(0b000_0000_0001_1110, 15, run_level(1, 9)),
    VlcEntry::new(0b000_0000_0001_1101, 15, run_level(1, 10)),
    VlcEntry::new(0b000_0000_0001_1100, 15, run_level(1, 11)),
    VlcEntry::new(0b000_0000_0001_1011, 15, run_level(1, 12)),
    VlcEntry::new(0b000_0000_0001_1010, 15, run_level(1, 13)),
    VlcEntry::new(0b000_0000_0001_1001, 15, run_level(1, 14)),
    VlcEntry::new(0b0000_0000_0001_0011, 16, run_level(1, 15)),
    VlcEntry::new(0b0000_0000_0001_0010, 16, run_level(1, 16)),
    VlcEntry::new(0b0000_0000_0001_0001, 16, run_level(1, 17)),
    VlcEntry::new(0b0000_0000_0001_0000, 16, run_level(1, 18)),
    VlcEntry::new(0b0000_0000_0001_0100, 16, run_level(6, 3)),
    VlcEntry::new(0b0000_0000_0001_1010, 16, run_level(11, 2)),
    VlcEntry::new(0b0000_0000_0001_1001, 16, run_level(12, 2)),
    VlcEntry::new(0b0000_0000_0001_1000, 16, run_level(13, 2)),
    VlcEntry::new(0b0000_0000_0001_0111, 16, run_level(14, 2)),
    VlcEntry::new(0b0000_0000_0001_0110, 16, run_level(15, 2)),
    VlcEntry::new(0b0000_0000_0001_0101, 16, run_level(16, 2)),
    VlcEntry::new(0b0000_0000_0001_1111, 16, run_level(27, 1)),
    VlcEntry::new(0b0000_0000_0001_1110, 16, run_level(28, 1)),
    VlcEntry::new(0b0000_0000_0001_1101, 16, run_level(29, 1)),
    VlcEntry::new(0b0000_0000_0001_1100, 16, run_level(30, 1)),
    VlcEntry::new(0b0000_0000_0001_1011, 16, run_level(31, 1)),
];

const DEFAULT_AC_TABLE: VlcTable<'static, AcCode> = match VlcTable::new(DEFAULT_AC_CODES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.14 declaration must be prefix-free"),
};

static DEFAULT_AC_LOOKUP: TwoLevelVlcLookup<'static, AcCode, 1024, 8> =
    match TwoLevelVlcLookup::new::<1024, 8>(DEFAULT_AC_TABLE, 10) {
        Some(lookup) => lookup,
        None => panic!("Table B.14 must fit its ten-bit primary lookup"),
    };

const ALTERNATE_AC_CODES: &[VlcEntry<AcCode>] = &[
    VlcEntry::new(0b0110, 4, AcCode::EndOfBlock),
    VlcEntry::new(0b10, 2, run_level(0, 1)),
    VlcEntry::new(0b010, 3, run_level(1, 1)),
    VlcEntry::new(0b110, 3, run_level(0, 2)),
    VlcEntry::new(0b0_0101, 5, run_level(2, 1)),
    VlcEntry::new(0b0111, 4, run_level(0, 3)),
    VlcEntry::new(0b0_0111, 5, run_level(3, 1)),
    VlcEntry::new(0b00_0110, 6, run_level(4, 1)),
    VlcEntry::new(0b0_0110, 5, run_level(1, 2)),
    VlcEntry::new(0b00_0111, 6, run_level(5, 1)),
    VlcEntry::new(0b000_0110, 7, run_level(6, 1)),
    VlcEntry::new(0b000_0100, 7, run_level(7, 1)),
    VlcEntry::new(0b1_1100, 5, run_level(0, 4)),
    VlcEntry::new(0b000_0111, 7, run_level(2, 2)),
    VlcEntry::new(0b000_0101, 7, run_level(8, 1)),
    VlcEntry::new(0b111_1000, 7, run_level(9, 1)),
    VlcEntry::new(0b00_0001, 6, AcCode::Escape),
    VlcEntry::new(0b1_1101, 5, run_level(0, 5)),
    VlcEntry::new(0b00_0101, 6, run_level(0, 6)),
    VlcEntry::new(0b111_1001, 7, run_level(1, 3)),
    VlcEntry::new(0b0010_0110, 8, run_level(3, 2)),
    VlcEntry::new(0b111_1010, 7, run_level(10, 1)),
    VlcEntry::new(0b0010_0001, 8, run_level(11, 1)),
    VlcEntry::new(0b0010_0101, 8, run_level(12, 1)),
    VlcEntry::new(0b0010_0100, 8, run_level(13, 1)),
    VlcEntry::new(0b00_0100, 6, run_level(0, 7)),
    VlcEntry::new(0b0010_0111, 8, run_level(1, 4)),
    VlcEntry::new(0b1111_1100, 8, run_level(2, 3)),
    VlcEntry::new(0b1111_1101, 8, run_level(4, 2)),
    VlcEntry::new(0b0_0000_0100, 9, run_level(5, 2)),
    VlcEntry::new(0b0_0000_0101, 9, run_level(14, 1)),
    VlcEntry::new(0b0_0000_0111, 9, run_level(15, 1)),
    VlcEntry::new(0b00_0000_1101, 10, run_level(16, 1)),
    VlcEntry::new(0b111_1011, 7, run_level(0, 8)),
    VlcEntry::new(0b111_1100, 7, run_level(0, 9)),
    VlcEntry::new(0b0010_0011, 8, run_level(0, 10)),
    VlcEntry::new(0b0010_0010, 8, run_level(0, 11)),
    VlcEntry::new(0b0010_0000, 8, run_level(1, 5)),
    VlcEntry::new(0b00_0000_1100, 10, run_level(2, 4)),
    VlcEntry::new(0b0000_0001_1100, 12, run_level(3, 3)),
    VlcEntry::new(0b0000_0001_0010, 12, run_level(4, 3)),
    VlcEntry::new(0b0000_0001_1110, 12, run_level(6, 2)),
    VlcEntry::new(0b0000_0001_0101, 12, run_level(7, 2)),
    VlcEntry::new(0b0000_0001_0001, 12, run_level(8, 2)),
    VlcEntry::new(0b0000_0001_1111, 12, run_level(17, 1)),
    VlcEntry::new(0b0000_0001_1010, 12, run_level(18, 1)),
    VlcEntry::new(0b0000_0001_1001, 12, run_level(19, 1)),
    VlcEntry::new(0b0000_0001_0111, 12, run_level(20, 1)),
    VlcEntry::new(0b0000_0001_0110, 12, run_level(21, 1)),
    VlcEntry::new(0b1111_1010, 8, run_level(0, 12)),
    VlcEntry::new(0b1111_1011, 8, run_level(0, 13)),
    VlcEntry::new(0b1111_1110, 8, run_level(0, 14)),
    VlcEntry::new(0b1111_1111, 8, run_level(0, 15)),
    VlcEntry::new(0b0_0000_0001_0110, 13, run_level(1, 6)),
    VlcEntry::new(0b0_0000_0001_0101, 13, run_level(1, 7)),
    VlcEntry::new(0b0_0000_0001_0100, 13, run_level(2, 5)),
    VlcEntry::new(0b0_0000_0001_0011, 13, run_level(3, 4)),
    VlcEntry::new(0b0_0000_0001_0010, 13, run_level(5, 3)),
    VlcEntry::new(0b0_0000_0001_0001, 13, run_level(9, 2)),
    VlcEntry::new(0b0_0000_0001_0000, 13, run_level(10, 2)),
    VlcEntry::new(0b0_0000_0001_1111, 13, run_level(22, 1)),
    VlcEntry::new(0b0_0000_0001_1110, 13, run_level(23, 1)),
    VlcEntry::new(0b0_0000_0001_1101, 13, run_level(24, 1)),
    VlcEntry::new(0b0_0000_0001_1100, 13, run_level(25, 1)),
    VlcEntry::new(0b0_0000_0001_1011, 13, run_level(26, 1)),
    VlcEntry::new(0b00_0000_0001_1111, 14, run_level(0, 16)),
    VlcEntry::new(0b00_0000_0001_1110, 14, run_level(0, 17)),
    VlcEntry::new(0b00_0000_0001_1101, 14, run_level(0, 18)),
    VlcEntry::new(0b00_0000_0001_1100, 14, run_level(0, 19)),
    VlcEntry::new(0b00_0000_0001_1011, 14, run_level(0, 20)),
    VlcEntry::new(0b00_0000_0001_1010, 14, run_level(0, 21)),
    VlcEntry::new(0b00_0000_0001_1001, 14, run_level(0, 22)),
    VlcEntry::new(0b00_0000_0001_1000, 14, run_level(0, 23)),
    VlcEntry::new(0b00_0000_0001_0111, 14, run_level(0, 24)),
    VlcEntry::new(0b00_0000_0001_0110, 14, run_level(0, 25)),
    VlcEntry::new(0b00_0000_0001_0101, 14, run_level(0, 26)),
    VlcEntry::new(0b00_0000_0001_0100, 14, run_level(0, 27)),
    VlcEntry::new(0b00_0000_0001_0011, 14, run_level(0, 28)),
    VlcEntry::new(0b00_0000_0001_0010, 14, run_level(0, 29)),
    VlcEntry::new(0b00_0000_0001_0001, 14, run_level(0, 30)),
    VlcEntry::new(0b00_0000_0001_0000, 14, run_level(0, 31)),
    VlcEntry::new(0b000_0000_0001_1000, 15, run_level(0, 32)),
    VlcEntry::new(0b000_0000_0001_0111, 15, run_level(0, 33)),
    VlcEntry::new(0b000_0000_0001_0110, 15, run_level(0, 34)),
    VlcEntry::new(0b000_0000_0001_0101, 15, run_level(0, 35)),
    VlcEntry::new(0b000_0000_0001_0100, 15, run_level(0, 36)),
    VlcEntry::new(0b000_0000_0001_0011, 15, run_level(0, 37)),
    VlcEntry::new(0b000_0000_0001_0010, 15, run_level(0, 38)),
    VlcEntry::new(0b000_0000_0001_0001, 15, run_level(0, 39)),
    VlcEntry::new(0b000_0000_0001_0000, 15, run_level(0, 40)),
    VlcEntry::new(0b000_0000_0001_1111, 15, run_level(1, 8)),
    VlcEntry::new(0b000_0000_0001_1110, 15, run_level(1, 9)),
    VlcEntry::new(0b000_0000_0001_1101, 15, run_level(1, 10)),
    VlcEntry::new(0b000_0000_0001_1100, 15, run_level(1, 11)),
    VlcEntry::new(0b000_0000_0001_1011, 15, run_level(1, 12)),
    VlcEntry::new(0b000_0000_0001_1010, 15, run_level(1, 13)),
    VlcEntry::new(0b000_0000_0001_1001, 15, run_level(1, 14)),
    VlcEntry::new(0b0000_0000_0001_0011, 16, run_level(1, 15)),
    VlcEntry::new(0b0000_0000_0001_0010, 16, run_level(1, 16)),
    VlcEntry::new(0b0000_0000_0001_0001, 16, run_level(1, 17)),
    VlcEntry::new(0b0000_0000_0001_0000, 16, run_level(1, 18)),
    VlcEntry::new(0b0000_0000_0001_0100, 16, run_level(6, 3)),
    VlcEntry::new(0b0000_0000_0001_1010, 16, run_level(11, 2)),
    VlcEntry::new(0b0000_0000_0001_1001, 16, run_level(12, 2)),
    VlcEntry::new(0b0000_0000_0001_1000, 16, run_level(13, 2)),
    VlcEntry::new(0b0000_0000_0001_0111, 16, run_level(14, 2)),
    VlcEntry::new(0b0000_0000_0001_0110, 16, run_level(15, 2)),
    VlcEntry::new(0b0000_0000_0001_0101, 16, run_level(16, 2)),
    VlcEntry::new(0b0000_0000_0001_1111, 16, run_level(27, 1)),
    VlcEntry::new(0b0000_0000_0001_1110, 16, run_level(28, 1)),
    VlcEntry::new(0b0000_0000_0001_1101, 16, run_level(29, 1)),
    VlcEntry::new(0b0000_0000_0001_1100, 16, run_level(30, 1)),
    VlcEntry::new(0b0000_0000_0001_1011, 16, run_level(31, 1)),
];

const ALTERNATE_AC_TABLE: VlcTable<'static, AcCode> = match VlcTable::new(ALTERNATE_AC_CODES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.15 declaration must be prefix-free"),
};

static ALTERNATE_AC_LOOKUP: TwoLevelVlcLookup<'static, AcCode, 1024, 8> =
    match TwoLevelVlcLookup::new::<1024, 8>(ALTERNATE_AC_TABLE, 10) {
        Some(lookup) => lookup,
        None => panic!("Table B.15 must fit its ten-bit primary lookup"),
    };

#[cfg(feature = "esp32p4-ac-packed")]
const PACKED_AC_ESCAPE: u16 = 1 << 15;

#[cfg(feature = "esp32p4-ac-packed")]
const NO_PACKED_AC_PAGE: u8 = u8::MAX;

#[cfg(feature = "esp32p4-ac-packed")]
struct PackedAcLookup {
    primary: [u16; 1024],
    page_by_primary: [u8; 1024],
    secondary: [[u16; 64]; 8],
}

#[cfg(feature = "esp32p4-ac-packed")]
const fn pack_ac_match(code: AcCode, bit_len: u8) -> u16 {
    let encoded_len = (bit_len - 1) as u16;
    match code {
        AcCode::EndOfBlock => encoded_len,
        AcCode::Escape => PACKED_AC_ESCAPE | encoded_len,
        AcCode::RunLevel { run, level } => {
            encoded_len | ((run as u16) << 4) | ((level as u16) << 9)
        }
    }
}

#[cfg(feature = "esp32p4-ac-packed")]
#[allow(clippy::cast_possible_truncation)]
const fn build_packed_ac_lookup(entries: &[VlcEntry<AcCode>]) -> PackedAcLookup {
    let mut primary = [0_u16; 1024];
    let mut page_by_primary = [NO_PACKED_AC_PAGE; 1024];
    let mut secondary = [[0_u16; 64]; 8];
    let mut page_count = 0_usize;
    let mut entry_index = 0_usize;
    while entry_index < entries.len() {
        let entry = entries[entry_index];
        let packed = pack_ac_match(entry.value, entry.bit_len);
        assert!(packed != 0, "zero is reserved for an empty AC slot");
        if entry.bit_len <= 10 {
            let expansion_bits = 10 - entry.bit_len;
            let first = (entry.code as usize) << expansion_bits;
            let end = first + (1_usize << expansion_bits);
            let mut slot = first;
            while slot < end {
                assert!(primary[slot] == 0, "AC VLC table must remain prefix-free");
                primary[slot] = packed;
                slot += 1;
            }
        } else {
            let primary_prefix = (entry.code >> (entry.bit_len - 10)) as usize;
            let page = if page_by_primary[primary_prefix] == NO_PACKED_AC_PAGE {
                assert!(page_count < 8, "AC VLC secondary page capacity exceeded");
                page_by_primary[primary_prefix] = page_count as u8;
                page_count += 1;
                page_count - 1
            } else {
                page_by_primary[primary_prefix] as usize
            };
            let suffix_len = entry.bit_len - 10;
            let suffix = (entry.code & ((1_u32 << suffix_len) - 1)) as usize;
            let expansion_bits = 6 - suffix_len;
            let first = suffix << expansion_bits;
            let end = first + (1_usize << expansion_bits);
            let mut slot = first;
            while slot < end {
                assert!(
                    secondary[page][slot] == 0,
                    "AC VLC table must remain prefix-free"
                );
                secondary[page][slot] = packed;
                slot += 1;
            }
        }
        entry_index += 1;
    }
    PackedAcLookup {
        primary,
        page_by_primary,
        secondary,
    }
}

#[cfg(feature = "esp32p4-ac-packed")]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static DEFAULT_AC_PACKED: PackedAcLookup = build_packed_ac_lookup(DEFAULT_AC_CODES);

#[cfg(feature = "esp32p4-ac-packed")]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static ALTERNATE_AC_PACKED: PackedAcLookup = build_packed_ac_lookup(ALTERNATE_AC_CODES);

#[cfg_attr(feature = "esp32p4-hot-tables", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-hot-tables", unsafe(link_section = ".dram1"))]
static ZIGZAG_TO_RASTER: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[cfg_attr(feature = "esp32p4-hot-tables", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-hot-tables", unsafe(link_section = ".dram1"))]
static ALTERNATE_TO_RASTER: [usize; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19,
    27, 34, 42, 50, 58, 35, 43, 51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53,
    61, 22, 30, 7, 15, 23, 31, 38, 46, 54, 62, 39, 47, 55, 63,
];

/// One completely variable-length-decoded intra block before inverse quantization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntraBlock {
    /// Decoded DC syntax and the AC start position.
    pub dc: IntraDcCoefficient,
    /// Quantized coefficients in row-major 8-by-8 raster order after inverse scan.
    pub coefficients: [i16; 64],
    /// Number of non-zero DC and AC coefficients.
    pub non_zero_count: u8,
    /// Payload-relative bit position immediately after end-of-block.
    pub next_bit_offset: usize,
}

/// One completely variable-length-decoded non-intra block.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NonIntraBlock {
    /// Quantized coefficients in row-major 8-by-8 raster order after inverse scan.
    pub coefficients: [i16; 64],
    /// Number of non-zero coefficients.
    pub non_zero_count: u8,
    /// Payload-relative bit position immediately after end-of-block.
    pub next_bit_offset: usize,
}

impl NonIntraBlock {
    pub(crate) const fn empty() -> Self {
        Self {
            coefficients: [0; 64],
            non_zero_count: 0,
            next_bit_offset: 0,
        }
    }
}

/// Decodes one complete intra block using the default AC VLC and normal zigzag scan.
///
/// The selected DC predictor is committed only after valid end-of-block syntax.
/// Every error leaves all three predictors unchanged. Coefficients remain
/// quantized; this function does not perform inverse quantization, mismatch
/// control, IDCT, or pixel reconstruction.
///
/// # Errors
///
/// Returns positional incomplete or malformed errors for truncated/invalid VLCs,
/// signs and escape fields, forbidden escape levels, and runs beyond coefficient
/// 63.
pub fn decode_intra_block(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
) -> Result<IntraBlock, DecodeError> {
    decode_intra_block_with_options(
        unit,
        bit_offset,
        component,
        predictors,
        PictureBlockCodingOptions::DEFAULT,
    )
}

/// Decodes one complete intra block with picture-signalled coding options.
///
/// The selected DC predictor is committed only after valid end-of-block syntax.
/// Every error leaves all three predictors unchanged. Coefficients remain
/// quantized; this function does not perform inverse quantization, mismatch
/// control, IDCT, or pixel reconstruction.
///
/// # Errors
///
/// Returns positional incomplete or malformed errors for truncated/invalid VLCs,
/// signs and escape fields, forbidden escape levels, and runs beyond coefficient
/// 63.
pub fn decode_intra_block_with_options(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
    options: PictureBlockCodingOptions,
) -> Result<IntraBlock, DecodeError> {
    decode_intra_block_with_options_profiled(
        unit,
        bit_offset,
        component,
        predictors,
        options,
        &mut NoopDecodeProfiler,
    )
}

pub(crate) fn decode_intra_block_with_options_profiled<Profiler: DecodeProfiler>(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
    options: PictureBlockCodingOptions,
    profiler: &mut Profiler,
) -> Result<IntraBlock, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_ac(&mut reader, bit_offset, base_offset)?;
    decode_intra_block_with_options_from_reader_profiled(
        &mut reader,
        base_offset,
        component,
        predictors,
        options,
        profiler,
    )
}

pub(crate) fn decode_intra_block_with_options_from_reader_profiled<Profiler: DecodeProfiler>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
    options: PictureBlockCodingOptions,
    profiler: &mut Profiler,
) -> Result<IntraBlock, DecodeError> {
    let saved_predictors = *predictors;
    let dc = decode_intra_dc_block_with_precision_from_reader_profiled(
        reader,
        base_offset,
        component,
        predictors,
        options.dc_precision,
        profiler,
    )?;
    match decode_ac_coefficients_from_reader_profiled(
        reader,
        base_offset,
        dc,
        options.vlc_format,
        options.scan,
        profiler,
    ) {
        Ok(block) => Ok(block),
        Err(error) => {
            *predictors = saved_predictors;
            Err(error)
        }
    }
}

/// Decodes one coded non-intra block using `dct_coeff_first` followed by the
/// default `dct_coeff_next` VLC and the selected inverse scan.
///
/// # Errors
///
/// Returns positional incomplete or malformed errors without exposing partial
/// coefficient state.
pub fn decode_non_intra_block(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
    scan: CoefficientScan,
) -> Result<NonIntraBlock, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_ac(&mut reader, bit_offset, base_offset)?;
    let mut block = NonIntraBlock::empty();
    decode_non_intra_block_into_from_reader(&mut reader, scan, base_offset, &mut block)?;
    Ok(block)
}

/// Decodes one non-intra block into caller-owned storage from an already
/// positioned slice reader.
///
/// `block` must initially contain zero coefficients. The internal predicted
/// picture path supplies a fresh empty block for each coded block, avoiding a
/// second 128-byte copy while retaining the public transactional API above.
#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_non_intra_block_into_from_reader(
    reader: &mut BitReader<'_>,
    scan: CoefficientScan,
    base_offset: u64,
    block: &mut NonIntraBlock,
) -> Result<(), DecodeError> {
    debug_assert!(
        block
            .coefficients
            .iter()
            .all(|&coefficient| coefficient == 0)
    );
    let mut scan_index = 0_usize;
    let mut non_zero_count = 0_u8;

    let code_position = reader.position();
    let first_coefficient_sign = if reader.remaining() >= 16 {
        let window = reader.peek_u16_validated();
        if window & 0x8000 != 0 {
            reader.advance_validated(2);
            Some(window & 0x4000 != 0)
        } else {
            None
        }
    } else {
        let saved_reader = *reader;
        if read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0 {
            Some(read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0)
        } else {
            *reader = saved_reader;
            None
        }
    };
    if let Some(negative) = first_coefficient_sign {
        place_coefficient(
            &mut block.coefficients,
            &mut scan_index,
            0,
            if negative { -1 } else { 1 },
            scan,
            0,
            base_offset,
            code_position,
        )?;
        non_zero_count = 1;
    } else {
        let code = read_ac_code(reader, base_offset, IntraVlcFormat::Default)?;
        decode_non_intra_ac_code(
            code,
            reader,
            &mut block.coefficients,
            &mut scan_index,
            &mut non_zero_count,
            scan,
            base_offset,
            code_position,
        )?;
    }

    loop {
        let code_position = reader.position();
        let code = read_ac_code(reader, base_offset, IntraVlcFormat::Default)?;
        if code == AcCode::EndOfBlock {
            block.non_zero_count = non_zero_count;
            block.next_bit_offset = reader.position();
            return Ok(());
        }
        decode_non_intra_ac_code(
            code,
            reader,
            &mut block.coefficients,
            &mut scan_index,
            &mut non_zero_count,
            scan,
            base_offset,
            code_position,
        )?;
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "esp32p4-ac-packed", inline(always))]
#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
fn decode_non_intra_ac_code(
    code: AcCode,
    reader: &mut BitReader<'_>,
    coefficients: &mut [i16; 64],
    scan_index: &mut usize,
    non_zero_count: &mut u8,
    scan: CoefficientScan,
    base_offset: u64,
    code_position: usize,
) -> Result<(), DecodeError> {
    let (run, level) = match code {
        AcCode::EndOfBlock => {
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(base_offset, code_position),
                context: SyntaxContext::Block,
                kind: MalformedKind::ZeroValue {
                    field: SyntaxField::DctCoefficient,
                },
            }
            .into());
        }
        AcCode::Escape => {
            let run = read_bits(reader, 6, base_offset, SyntaxContext::Block)?;
            let level_position = reader.position();
            let raw_level = read_bits(reader, 12, base_offset, SyntaxContext::Block)?;
            (
                u8::try_from(run).expect("six-bit run fits u8"),
                decode_escape_level(raw_level, base_offset, level_position)?,
            )
        }
        AcCode::RunLevel { run, level } => {
            let negative = read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0;
            (
                run,
                if negative {
                    -i16::from(level)
                } else {
                    i16::from(level)
                },
            )
        }
    };
    place_coefficient(
        coefficients,
        scan_index,
        run,
        level,
        scan,
        0,
        base_offset,
        code_position,
    )?;
    *non_zero_count += 1;
    Ok(())
}

fn decode_ac_coefficients_from_reader_profiled<Profiler: DecodeProfiler>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    dc: IntraDcCoefficient,
    vlc_format: IntraVlcFormat,
    scan: CoefficientScan,
    profiler: &mut Profiler,
) -> Result<IntraBlock, DecodeError> {
    profiler.begin(DecodeProfileStage::IntraCoefficientBlockClear);
    let mut coefficients = [0_i16; 64];
    coefficients[0] = dc.value;
    profiler.end(DecodeProfileStage::IntraCoefficientBlockClear);
    let mut non_zero_count = u8::from(dc.value != 0);
    let mut scan_index = 1_usize;

    loop {
        let code_position = reader.position();
        profiler.begin(DecodeProfileStage::IntraAcVlc);
        let code = read_ac_code(reader, base_offset, vlc_format);
        profiler.end(DecodeProfileStage::IntraAcVlc);
        if let Ok(code) = code {
            let code_bits = reader.position() - code_position;
            profiler.event(if code_bits <= 10 {
                DecodeProfileEvent::IntraAcPrimaryCode
            } else {
                DecodeProfileEvent::IntraAcLongCode
            });
            profiler.event(match code {
                AcCode::EndOfBlock => DecodeProfileEvent::IntraAcEndOfBlock,
                AcCode::Escape => DecodeProfileEvent::IntraAcEscape,
                AcCode::RunLevel { .. } => DecodeProfileEvent::IntraAcRunLevel,
            });
        }
        match code? {
            AcCode::EndOfBlock => {
                return Ok(IntraBlock {
                    dc,
                    coefficients,
                    non_zero_count,
                    next_bit_offset: reader.position(),
                });
            }
            AcCode::Escape => {
                profiler.begin(DecodeProfileStage::IntraAcPayload);
                let payload = (|| {
                    let run = read_bits(reader, 6, base_offset, SyntaxContext::Block)?;
                    let level_position = reader.position();
                    let raw_level = read_bits(reader, 12, base_offset, SyntaxContext::Block)?;
                    let level = decode_escape_level(raw_level, base_offset, level_position)?;
                    Ok::<_, DecodeError>((u8::try_from(run).expect("six-bit run fits u8"), level))
                })();
                profiler.end(DecodeProfileStage::IntraAcPayload);
                let (run, level) = payload?;

                profiler.begin(DecodeProfileStage::IntraCoefficientPlacement);
                let placement = place_coefficient(
                    &mut coefficients,
                    &mut scan_index,
                    run,
                    level,
                    scan,
                    1,
                    base_offset,
                    code_position,
                );
                profiler.end(DecodeProfileStage::IntraCoefficientPlacement);
                placement?;
                non_zero_count += 1;
            }
            AcCode::RunLevel { run, level } => {
                profiler.begin(DecodeProfileStage::IntraAcPayload);
                let signed_level =
                    read_bits(reader, 1, base_offset, SyntaxContext::Block).map(|negative| {
                        if negative != 0 {
                            -i16::from(level)
                        } else {
                            i16::from(level)
                        }
                    });
                profiler.end(DecodeProfileStage::IntraAcPayload);
                let signed_level = signed_level?;

                profiler.begin(DecodeProfileStage::IntraCoefficientPlacement);
                let placement = place_coefficient(
                    &mut coefficients,
                    &mut scan_index,
                    run,
                    signed_level,
                    scan,
                    1,
                    base_offset,
                    code_position,
                );
                profiler.end(DecodeProfileStage::IntraCoefficientPlacement);
                placement?;
                non_zero_count += 1;
            }
        }
    }
}

#[cfg(feature = "esp32p4-ac-packed")]
#[allow(clippy::inline_always)]
#[inline(always)]
fn unpack_ac_match(packed: u16) -> (u8, AcCode) {
    let bit_len = ((packed & 0x0f) as u8) + 1;
    if packed & PACKED_AC_ESCAPE != 0 {
        return (bit_len, AcCode::Escape);
    }
    let level = ((packed >> 9) & 0x3f) as u8;
    if level == 0 {
        return (bit_len, AcCode::EndOfBlock);
    }
    (
        bit_len,
        AcCode::RunLevel {
            run: ((packed >> 4) & 0x1f) as u8,
            level,
        },
    )
}

#[cfg(feature = "esp32p4-ac-packed")]
#[allow(clippy::inline_always)]
#[inline(always)]
fn read_packed_ac_match(reader: &mut BitReader<'_>, vlc_format: IntraVlcFormat) -> Option<AcCode> {
    if reader.remaining() < 16 {
        return None;
    }
    let lookup = match vlc_format {
        IntraVlcFormat::Default => &DEFAULT_AC_PACKED,
        IntraVlcFormat::Alternate => &ALTERNATE_AC_PACKED,
    };
    let window = reader.peek_u16_validated();
    let primary = usize::from(window >> 6);
    let mut packed = lookup.primary[primary];
    if packed == 0 {
        let page = lookup.page_by_primary[primary];
        if page != NO_PACKED_AC_PAGE {
            packed = lookup.secondary[usize::from(page)][usize::from(window & 0x3f)];
        }
    }
    if packed == 0 {
        return None;
    }
    let (bit_len, code) = unpack_ac_match(packed);
    reader.advance_validated(bit_len);
    Some(code)
}

#[cfg_attr(feature = "esp32p4-iram-hot", allow(unsafe_code))]
#[cfg_attr(feature = "esp32p4-iram-hot", unsafe(link_section = ".iram1"))]
#[cfg_attr(feature = "esp32p4-ac-packed", inline(always))]
fn read_ac_code(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<AcCode, DecodeError> {
    #[cfg(feature = "esp32p4-ac-packed")]
    if let Some(code) = read_packed_ac_match(reader, vlc_format) {
        return Ok(code);
    }

    let lookup = match vlc_format {
        IntraVlcFormat::Default => &DEFAULT_AC_LOOKUP,
        IntraVlcFormat::Alternate => &ALTERNATE_AC_LOOKUP,
    };
    lookup.read_10_6(reader).map_err(|error| match error {
        VlcReadError::EndOfInput {
            position,
            needed_bits,
            remaining_bits,
        } => IncompleteError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Block,
            needed_bits: usize::from(needed_bits),
            remaining_bits,
        }
        .into(),
        VlcReadError::InvalidCode {
            position,
            examined_bits,
        } => MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Block,
            kind: MalformedKind::InvalidVlc {
                field: SyntaxField::DctCoefficient,
                examined_bits,
            },
        }
        .into(),
    })
}

fn decode_escape_level(
    raw_level: u32,
    base_offset: u64,
    relative_position: usize,
) -> Result<i16, DecodeError> {
    let position = StreamPosition::from_relative_bits(base_offset, relative_position);
    if raw_level == 0 {
        return Err(MalformedError {
            position,
            context: SyntaxContext::Block,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::DctEscapeLevel,
            },
        }
        .into());
    }
    if raw_level == 0x800 {
        return Err(MalformedError {
            position,
            context: SyntaxContext::Block,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::DctEscapeLevel,
                value: raw_level,
            },
        }
        .into());
    }

    let level = if raw_level & 0x800 == 0 {
        i32::try_from(raw_level).expect("positive 12-bit level fits i32")
    } else {
        i32::try_from(raw_level).expect("negative 12-bit level fits i32") - 0x1000
    };
    Ok(i16::try_from(level).expect("legal escape level fits i16"))
}

#[allow(clippy::too_many_arguments)]
fn place_coefficient(
    coefficients: &mut [i16; 64],
    scan_index: &mut usize,
    run: u8,
    level: i16,
    scan: CoefficientScan,
    minimum_index: u32,
    base_offset: u64,
    code_position: usize,
) -> Result<(), DecodeError> {
    let coefficient_index = scan_index.saturating_add(usize::from(run));
    if coefficient_index >= 64 {
        return Err(MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, code_position),
            context: SyntaxContext::Block,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::DctCoefficientIndex,
                minimum: minimum_index,
                maximum: 63,
                actual: u32::try_from(coefficient_index).unwrap_or(u32::MAX),
            },
        }
        .into());
    }
    let raster_index = match scan {
        CoefficientScan::ZigZag => ZIGZAG_TO_RASTER[coefficient_index],
        CoefficientScan::Alternate => ALTERNATE_TO_RASTER[coefficient_index],
    };
    coefficients[raster_index] = level;
    *scan_index = coefficient_index + 1;
    Ok(())
}

fn skip_to_ac(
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
                context: SyntaxContext::Block,
                needed_bits: bit_count,
                remaining_bits: reader.remaining(),
            }
            .into());
        }
        bit_count -= usize::from(chunk);
    }
    Ok(())
}

#[cfg(test)]
mod lookup_tests {
    use super::{ALTERNATE_AC_LOOKUP, ALTERNATE_AC_TABLE, DEFAULT_AC_LOOKUP, DEFAULT_AC_TABLE};
    use crate::BitReader;

    #[cfg(feature = "esp32p4-ac-packed")]
    use super::read_packed_ac_match;
    #[cfg(feature = "esp32p4-ac-packed")]
    use crate::IntraVlcFormat;

    #[cfg(feature = "esp32p4-ac-packed")]
    #[test]
    fn packed_ac_lookups_match_scalar_tables_for_every_sixteen_bit_prefix() {
        for prefix in 0_u16..=u16::MAX {
            let bytes = prefix.to_be_bytes();
            for (format, table) in [
                (IntraVlcFormat::Default, DEFAULT_AC_TABLE),
                (IntraVlcFormat::Alternate, ALTERNATE_AC_TABLE),
            ] {
                let mut packed_reader = BitReader::new(&bytes);
                let mut scalar_reader = packed_reader;
                let packed = read_packed_ac_match(&mut packed_reader, format);
                let scalar = table.read(&mut scalar_reader).ok();
                assert_eq!(packed, scalar);
                assert_eq!(packed_reader.position(), scalar_reader.position());
            }
        }
    }

    #[test]
    fn compact_ac_lookups_match_scalar_tables_for_every_sixteen_bit_prefix() {
        for prefix in 0_u16..=u16::MAX {
            let bytes = prefix.to_be_bytes();

            let mut default_scalar = BitReader::new(&bytes);
            let mut default_compact = default_scalar;
            assert_eq!(
                DEFAULT_AC_LOOKUP.read(&mut default_compact),
                DEFAULT_AC_TABLE.read(&mut default_scalar)
            );
            assert_eq!(default_compact.position(), default_scalar.position());

            let mut alternate_scalar = BitReader::new(&bytes);
            let mut alternate_compact = alternate_scalar;
            assert_eq!(
                ALTERNATE_AC_LOOKUP.read(&mut alternate_compact),
                ALTERNATE_AC_TABLE.read(&mut alternate_scalar)
            );
            assert_eq!(alternate_compact.position(), alternate_scalar.position());
        }
    }

    #[test]
    fn single_window_ac_lookups_match_scalar_at_every_alignment() {
        for prefix in 0_u16..=u16::MAX {
            for position in 0_u8..8 {
                let framed = u32::from(prefix) << (8 - position);
                let encoded = framed.to_be_bytes();
                let bytes = &encoded[1..];

                for (lookup, table) in [
                    (&DEFAULT_AC_LOOKUP, DEFAULT_AC_TABLE),
                    (&ALTERNATE_AC_LOOKUP, ALTERNATE_AC_TABLE),
                ] {
                    let mut scalar = BitReader::new(bytes);
                    let mut compact = scalar;
                    scalar.skip_bits(position).expect("alignment fits");
                    compact.skip_bits(position).expect("alignment fits");

                    assert_eq!(lookup.read_10_6(&mut compact), table.read(&mut scalar));
                    assert_eq!(compact.position(), scalar.position());
                }
            }

            let bytes = prefix.to_be_bytes();
            for position in 1_u8..=16 {
                for (lookup, table) in [
                    (&DEFAULT_AC_LOOKUP, DEFAULT_AC_TABLE),
                    (&ALTERNATE_AC_LOOKUP, ALTERNATE_AC_TABLE),
                ] {
                    let mut scalar = BitReader::new(&bytes);
                    let mut compact = scalar;
                    scalar.skip_bits(position).expect("position fits");
                    compact.skip_bits(position).expect("position fits");

                    assert_eq!(lookup.read_10_6(&mut compact), table.read(&mut scalar));
                    assert_eq!(compact.position(), scalar.position());
                }
            }
        }
    }
}
