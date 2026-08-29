//! Intra and non-intra block decoding from ITU-T H.262 (02/2000), second edition,
//! clauses 6.2.6, 7.2.2, and 7.3, Table 7-3, Figures 7-2 and 7-3, and
//! Annex B Tables B.14 to B.16.

use crate::{
    BitReader, CoefficientScan, DecodeError, IncompleteError, IntraDcCoefficient, IntraDcComponent,
    IntraVlcFormat, MalformedError, MalformedKind, PictureBlockCodingOptions, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, VlcEntry, VlcReadError, VlcTable,
    dc::decode_intra_dc_block_with_precision, sequence::read_bits, vlc::TwoLevelVlcLookup,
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

const ZIGZAG_TO_RASTER: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const ALTERNATE_TO_RASTER: [usize; 64] = [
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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NonIntraBlock {
    /// Quantized coefficients in row-major 8-by-8 raster order after inverse scan.
    pub coefficients: [i16; 64],
    /// Number of non-zero coefficients.
    pub non_zero_count: u8,
    /// Payload-relative bit position immediately after end-of-block.
    pub next_bit_offset: usize,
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
    let saved_predictors = *predictors;
    let dc = decode_intra_dc_block_with_precision(
        unit,
        bit_offset,
        component,
        predictors,
        options.dc_precision,
    )?;
    match decode_ac_coefficients(unit, dc, options.vlc_format, options.scan) {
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
    let mut coefficients = [0_i16; 64];
    let mut scan_index = 0_usize;
    let mut non_zero_count = 0_u8;

    let code_position = reader.position();
    let saved = reader;
    if read_bits(&mut reader, 1, base_offset, SyntaxContext::Block)? != 0 {
        let negative = read_bits(&mut reader, 1, base_offset, SyntaxContext::Block)? != 0;
        place_coefficient(
            &mut coefficients,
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
        reader = saved;
        let code = read_ac_code(&mut reader, base_offset, IntraVlcFormat::Default)?;
        decode_non_intra_ac_code(
            code,
            &mut reader,
            &mut coefficients,
            &mut scan_index,
            &mut non_zero_count,
            scan,
            base_offset,
            code_position,
        )?;
    }

    loop {
        let code_position = reader.position();
        let code = read_ac_code(&mut reader, base_offset, IntraVlcFormat::Default)?;
        if code == AcCode::EndOfBlock {
            return Ok(NonIntraBlock {
                coefficients,
                non_zero_count,
                next_bit_offset: reader.position(),
            });
        }
        decode_non_intra_ac_code(
            code,
            &mut reader,
            &mut coefficients,
            &mut scan_index,
            &mut non_zero_count,
            scan,
            base_offset,
            code_position,
        )?;
    }
}

#[allow(clippy::too_many_arguments)]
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

fn decode_ac_coefficients(
    unit: StartCodeUnit<'_>,
    dc: IntraDcCoefficient,
    vlc_format: IntraVlcFormat,
    scan: CoefficientScan,
) -> Result<IntraBlock, DecodeError> {
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_ac(&mut reader, dc.next_bit_offset, base_offset)?;
    let mut coefficients = [0_i16; 64];
    coefficients[0] = dc.value;
    let mut non_zero_count = u8::from(dc.value != 0);
    let mut scan_index = 1_usize;

    loop {
        let code_position = reader.position();
        match read_ac_code(&mut reader, base_offset, vlc_format)? {
            AcCode::EndOfBlock => {
                return Ok(IntraBlock {
                    dc,
                    coefficients,
                    non_zero_count,
                    next_bit_offset: reader.position(),
                });
            }
            AcCode::Escape => {
                let run = read_bits(&mut reader, 6, base_offset, SyntaxContext::Block)?;
                let level_position = reader.position();
                let raw_level = read_bits(&mut reader, 12, base_offset, SyntaxContext::Block)?;
                let level = decode_escape_level(raw_level, base_offset, level_position)?;
                place_coefficient(
                    &mut coefficients,
                    &mut scan_index,
                    u8::try_from(run).expect("six-bit run fits u8"),
                    level,
                    scan,
                    1,
                    base_offset,
                    code_position,
                )?;
                non_zero_count += 1;
            }
            AcCode::RunLevel { run, level } => {
                let negative = read_bits(&mut reader, 1, base_offset, SyntaxContext::Block)? != 0;
                let signed_level = if negative {
                    -i16::from(level)
                } else {
                    i16::from(level)
                };
                place_coefficient(
                    &mut coefficients,
                    &mut scan_index,
                    run,
                    signed_level,
                    scan,
                    1,
                    base_offset,
                    code_position,
                )?;
                non_zero_count += 1;
            }
        }
    }
}

fn read_ac_code(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<AcCode, DecodeError> {
    let lookup = match vlc_format {
        IntraVlcFormat::Default => &DEFAULT_AC_LOOKUP,
        IntraVlcFormat::Alternate => &ALTERNATE_AC_LOOKUP,
    };
    lookup.read(reader).map_err(|error| match error {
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
}
