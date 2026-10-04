//! Intra and non-intra block decoding from ITU-T H.262 (02/2000), second edition,
//! clauses 6.2.6, 7.2.2, and 7.3, Table 7-3, Figures 7-2 and 7-3, and
//! Annex B Tables B.14 to B.16.

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
use crate::InverseQuantizedIntraBlock;
#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
use crate::NonIntraQuantizerMatrix;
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DecodedAcCode {
    EndOfBlock,
    Escape,
    RunLevel { run: u8, level: i16 },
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

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
const PACKED_AC_ESCAPE: u16 = 1 << 15;

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
const NO_PACKED_AC_PAGE: u8 = u8::MAX;

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
struct PackedAcLookup {
    primary: [u16; 1024],
    page_by_primary: [u8; 1024],
    secondary: [[u16; 64]; 8],
}

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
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

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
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

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static DEFAULT_AC_PACKED: PackedAcLookup = build_packed_ac_lookup(DEFAULT_AC_CODES);

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static ALTERNATE_AC_PACKED: PackedAcLookup = build_packed_ac_lookup(ALTERNATE_AC_CODES);

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static ZIGZAG_TO_RASTER: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static ALTERNATE_TO_RASTER: [u8; 64] = [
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

/// Intra coefficients reconstructed during VLC placement by the ESP hot path.
#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
pub(crate) struct FusedIntraBlock {
    pub coefficients: InverseQuantizedIntraBlock,
    pub non_zero_count: u8,
}

/// One completely variable-length-decoded non-intra block.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NonIntraBlock {
    /// Quantized coefficients in row-major 8-by-8 raster order after inverse scan.
    pub coefficients: [i16; 64],
    /// Number of non-zero coefficients.
    pub non_zero_count: u8,
    /// Raster-order bitmap of the non-zero coefficients.
    ///
    /// Bit `n` corresponds to `coefficients[n]`. This lets sparse platform
    /// quantizers visit only coded values without rescanning all 64 entries.
    pub non_zero_mask: u64,
    /// Payload-relative bit position immediately after end-of-block.
    pub next_bit_offset: usize,
}

impl NonIntraBlock {
    pub(crate) const fn empty() -> Self {
        Self {
            coefficients: [0; 64],
            non_zero_count: 0,
            non_zero_mask: 0,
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

/// Decodes and inverse-quantizes intra coefficients as they are placed.
///
/// This platform-selected path preserves the checked VLC and predictor
/// transaction boundaries while removing the second complete coefficient
/// pass performed by the general policy API.
#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_quantized_intra_block_from_reader_profiled<Profiler: DecodeProfiler>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    component: IntraDcComponent,
    predictors: &mut [i16; 3],
    options: PictureBlockCodingOptions,
    quantizer_scale: i32,
    weights: &[u8; 64],
    profiler: &mut Profiler,
) -> Result<FusedIntraBlock, DecodeError> {
    let saved_predictors = *predictors;
    let dc = decode_intra_dc_block_with_precision_from_reader_profiled(
        reader,
        base_offset,
        component,
        predictors,
        options.dc_precision,
        profiler,
    )?;
    let decoded = decode_quantized_intra_ac_from_reader_profiled(
        reader,
        base_offset,
        dc,
        options.vlc_format,
        options.scan,
        options.dc_precision,
        quantizer_scale,
        weights,
        profiler,
    );
    if decoded.is_err() {
        *predictors = saved_predictors;
    }
    decoded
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
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_non_intra_block_into_from_reader(
    reader: &mut BitReader<'_>,
    scan: CoefficientScan,
    base_offset: u64,
    block: &mut NonIntraBlock,
) -> Result<(), DecodeError> {
    decode_non_intra_block_into_from_reader_impl::<false, false, false, false>(
        reader,
        scan,
        base_offset,
        block,
        &mut FusedNonIntraQuantization {
            quantizer_scale: 0,
            quantizer_scale_code: 0,
            weights: &[0; 64],
            sum: 0,
        },
    )
}

/// Decodes and inverse-quantizes each coefficient as it is placed.
///
/// This hot platform path is numerically identical to applying H.262 clause
/// 7.4.2.3 inverse quantization and mismatch control after VLC decoding, but it
/// avoids revisiting the sparse coefficient set in a second pass.
#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn decode_quantized_non_intra_block_into_from_reader<const LINEAR_DEFAULT: bool>(
    reader: &mut BitReader<'_>,
    scan: CoefficientScan,
    base_offset: u64,
    block: &mut NonIntraBlock,
    quantizer_scale: i32,
    quantizer_scale_code: u8,
    weights: &[u8; 64],
) -> Result<(), DecodeError> {
    const MAX_COEFFICIENT_BITS: usize = 64 * 24;
    let fast_window = reader.remaining() >= MAX_COEFFICIENT_BITS;
    let mut quantization = FusedNonIntraQuantization {
        quantizer_scale,
        quantizer_scale_code,
        weights,
        sum: 0,
    };
    if fast_window {
        decode_non_intra_block_into_from_reader_impl::<true, LINEAR_DEFAULT, false, true>(
            reader,
            scan,
            base_offset,
            block,
            &mut quantization,
        )
    } else {
        decode_non_intra_block_into_from_reader_impl::<true, LINEAR_DEFAULT, false, false>(
            reader,
            scan,
            base_offset,
            block,
            &mut quantization,
        )
    }
}

/// Uses the default matrix's exact constant weight with non-linear scales.
#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_quantized_default_matrix_non_intra_block_into_from_reader(
    reader: &mut BitReader<'_>,
    scan: CoefficientScan,
    base_offset: u64,
    block: &mut NonIntraBlock,
    quantizer_scale: i32,
) -> Result<(), DecodeError> {
    const MAX_COEFFICIENT_BITS: usize = 64 * 24;
    let fast_window = reader.remaining() >= MAX_COEFFICIENT_BITS;
    let mut quantization = FusedNonIntraQuantization {
        quantizer_scale,
        quantizer_scale_code: 0,
        weights: NonIntraQuantizerMatrix::DEFAULT.raster_order(),
        sum: 0,
    };
    if fast_window {
        decode_non_intra_block_into_from_reader_impl::<true, false, true, true>(
            reader,
            scan,
            base_offset,
            block,
            &mut quantization,
        )
    } else {
        decode_non_intra_block_into_from_reader_impl::<true, false, true, false>(
            reader,
            scan,
            base_offset,
            block,
            &mut quantization,
        )
    }
}

struct FusedNonIntraQuantization<'a> {
    quantizer_scale: i32,
    quantizer_scale_code: u8,
    weights: &'a [u8; 64],
    sum: i32,
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[allow(clippy::too_many_lines)]
fn decode_non_intra_block_into_from_reader_impl<
    const QUANTIZED: bool,
    const LINEAR_DEFAULT: bool,
    const DEFAULT_MATRIX: bool,
    const FAST_WINDOW: bool,
>(
    reader: &mut BitReader<'_>,
    scan: CoefficientScan,
    base_offset: u64,
    block: &mut NonIntraBlock,
    quantization: &mut FusedNonIntraQuantization<'_>,
) -> Result<(), DecodeError> {
    debug_assert!(
        block
            .coefficients
            .iter()
            .all(|&coefficient| coefficient == 0)
    );
    let mut scan_index = 0_usize;
    let mut non_zero_count = 0_u8;
    let scan_to_raster = scan_to_raster(scan);

    let code_position = reader.position();
    let first_direct_coefficient = if FAST_WINDOW || reader.remaining() >= 16 {
        let window = if FAST_WINDOW {
            reader.peek_u16_wide_validated()
        } else {
            reader.peek_u16_validated()
        };
        if window & 0x8000 != 0 {
            reader.advance_validated(2);
            Some((0, if window & 0x4000 != 0 { -1 } else { 1 }))
        } else if QUANTIZED && FAST_WINDOW && window & 0x4000 != 0 {
            // H.262 (02/2000), Table B.14: all `01` codes are one of
            // three run-level values followed by a sign bit.
            let (run, magnitude, negative, bits) = if window & 0x2000 != 0 {
                (1, 1, window & 0x1000 != 0, 4)
            } else if window & 0x1000 == 0 {
                (0, 2, window & 0x0800 != 0, 5)
            } else {
                (2, 1, window & 0x0800 != 0, 5)
            };
            reader.advance_validated(bits);
            Some((run, if negative { -magnitude } else { magnitude }))
        } else {
            None
        }
    } else {
        let saved_reader = *reader;
        if read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0 {
            Some((
                0,
                if read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0 {
                    -1
                } else {
                    1
                },
            ))
        } else {
            *reader = saved_reader;
            None
        }
    };
    if let Some((run, level)) = first_direct_coefficient {
        let raster_index = coefficient_raster_index_from_map(
            &mut scan_index,
            run,
            scan_to_raster,
            0,
            base_offset,
            code_position,
        )?;
        if !QUANTIZED {
            block.coefficients[raster_index] = level;
        }
        inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
            block,
            raster_index,
            level,
            quantization,
        );
        if !QUANTIZED {
            block.non_zero_mask |= 1_u64 << raster_index;
        }
        non_zero_count = 1;
    } else {
        let code =
            read_decoded_ac_code_impl::<FAST_WINDOW>(reader, base_offset, IntraVlcFormat::Default)?;
        let (raster_index, level) = decode_non_intra_ac_code::<QUANTIZED>(
            code,
            reader,
            &mut block.coefficients,
            &mut scan_index,
            &mut non_zero_count,
            &mut block.non_zero_mask,
            scan_to_raster,
            base_offset,
            code_position,
        )?;
        inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
            block,
            raster_index,
            level,
            quantization,
        );
    }

    loop {
        let code_position = reader.position();
        #[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
        if QUANTIZED && FAST_WINDOW && scan_index < 64 {
            let window = reader.peek_u16_wide_validated();
            // H.262 (02/2000), Table B.14: every code beginning with one is
            // either end-of-block (10) or run zero, level one (11 + sign).
            if window & 0x8000 != 0 {
                if window & 0x4000 == 0 {
                    reader.advance_validated(2);
                    finish_fused_non_intra_quantization::<QUANTIZED>(block, quantization);
                    block.non_zero_count = non_zero_count;
                    block.next_bit_offset = reader.position();
                    return Ok(());
                }
                let negative = window & 0x2000 != 0;
                reader.advance_validated(3);
                let raster_index = coefficient_raster_index_from_map(
                    &mut scan_index,
                    0,
                    scan_to_raster,
                    0,
                    base_offset,
                    code_position,
                )?;
                inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
                    block,
                    raster_index,
                    if negative { -1 } else { 1 },
                    quantization,
                );
                non_zero_count += 1;
                continue;
            }
            if window & 0x4000 != 0 {
                // H.262 (02/2000), Table B.14: prefix `01` contains
                // `011`, `0100`, and `0101`, each followed by a sign bit.
                let (run, magnitude, negative, bits) = if window & 0x2000 != 0 {
                    (1, 1, window & 0x1000 != 0, 4)
                } else if window & 0x1000 == 0 {
                    (0, 2, window & 0x0800 != 0, 5)
                } else {
                    (2, 1, window & 0x0800 != 0, 5)
                };
                reader.advance_validated(bits);
                let raster_index = coefficient_raster_index_from_map(
                    &mut scan_index,
                    run,
                    scan_to_raster,
                    0,
                    base_offset,
                    code_position,
                )?;
                inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
                    block,
                    raster_index,
                    if negative { -magnitude } else { magnitude },
                    quantization,
                );
                non_zero_count += 1;
                continue;
            }
            if let Some(packed) = lookup_packed_ac_window(window, IntraVlcFormat::Default) {
                let bit_len = ((packed & 0x0f) as u8) + 1;
                if packed & PACKED_AC_ESCAPE == 0 {
                    let magnitude = ((packed >> 9) & 0x3f).cast_signed();
                    // Table B.14 has only one end code, `10`. The prefix-one
                    // path above consumed it, so this entry has a level.
                    debug_assert_ne!(magnitude, 0);
                    let negative = if bit_len < 16 {
                        let negative = window & (0x8000_u16 >> bit_len) != 0;
                        reader.advance_validated(bit_len + 1);
                        negative
                    } else {
                        reader.advance_validated(bit_len);
                        read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0
                    };
                    let run = ((packed >> 4) & 0x1f) as u8;
                    let raster_index = coefficient_raster_index_from_map(
                        &mut scan_index,
                        run,
                        scan_to_raster,
                        0,
                        base_offset,
                        code_position,
                    )?;
                    inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
                        block,
                        raster_index,
                        if negative { -magnitude } else { magnitude },
                        quantization,
                    );
                    non_zero_count += 1;
                    continue;
                }
                reader.advance_validated(bit_len);
                let run = u8::try_from(read_bits(reader, 6, base_offset, SyntaxContext::Block)?)
                    .expect("six-bit run fits u8");
                let level_position = reader.position();
                let raw_level = read_bits(reader, 12, base_offset, SyntaxContext::Block)?;
                let level = decode_escape_level(raw_level, base_offset, level_position)?;
                let raster_index = coefficient_raster_index_from_map(
                    &mut scan_index,
                    run,
                    scan_to_raster,
                    0,
                    base_offset,
                    code_position,
                )?;
                inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
                    block,
                    raster_index,
                    level,
                    quantization,
                );
                non_zero_count += 1;
                continue;
            }
        }
        let code = if FAST_WINDOW && scan_index < 64 {
            read_decoded_ac_code_impl::<true>(reader, base_offset, IntraVlcFormat::Default)?
        } else {
            read_decoded_ac_code_impl::<false>(reader, base_offset, IntraVlcFormat::Default)?
        };
        if code == DecodedAcCode::EndOfBlock {
            finish_fused_non_intra_quantization::<QUANTIZED>(block, quantization);
            block.non_zero_count = non_zero_count;
            block.next_bit_offset = reader.position();
            return Ok(());
        }
        let (raster_index, level) = decode_non_intra_ac_code::<QUANTIZED>(
            code,
            reader,
            &mut block.coefficients,
            &mut scan_index,
            &mut non_zero_count,
            &mut block.non_zero_mask,
            scan_to_raster,
            base_offset,
            code_position,
        )?;
        inverse_quantize_placed_coefficient::<QUANTIZED, LINEAR_DEFAULT, DEFAULT_MATRIX>(
            block,
            raster_index,
            level,
            quantization,
        );
    }
}

#[inline]
fn inverse_quantize_placed_coefficient<
    const QUANTIZED: bool,
    const LINEAR_DEFAULT: bool,
    const DEFAULT_MATRIX: bool,
>(
    block: &mut NonIntraBlock,
    raster_index: usize,
    quantized: i16,
    quantization: &mut FusedNonIntraQuantization<'_>,
) {
    if !QUANTIZED {
        return;
    }
    let quantized = i32::from(quantized);
    // AC run-level and escape syntax reject zero. A signed shift gives the
    // nonzero sign without the zero case needed by i32::signum.
    debug_assert_ne!(quantized, 0);
    let signed_odd = (quantized << 1) + ((quantized >> 31) | 1);
    let reconstructed = if LINEAR_DEFAULT {
        signed_odd * i32::from(quantization.quantizer_scale_code)
    } else if DEFAULT_MATRIX {
        signed_odd * quantization.quantizer_scale / 2
    } else {
        signed_odd * i32::from(quantization.weights[raster_index]) * quantization.quantizer_scale
            / 32
    }
    .clamp(-2048, 2047);
    block.coefficients[raster_index] =
        i16::try_from(reconstructed).expect("clamped coefficient fits i16");
    quantization.sum += reconstructed;
}

#[inline]
fn finish_fused_non_intra_quantization<const QUANTIZED: bool>(
    block: &mut NonIntraBlock,
    quantization: &FusedNonIntraQuantization<'_>,
) {
    if QUANTIZED && quantization.sum & 1 == 0 {
        let coefficient = &mut block.coefficients[63];
        *coefficient = if *coefficient & 1 == 0 {
            *coefficient + 1
        } else {
            *coefficient - 1
        };
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(target_os = "espidf", inline(always))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn decode_non_intra_ac_code<const QUANTIZED: bool>(
    code: DecodedAcCode,
    reader: &mut BitReader<'_>,
    coefficients: &mut [i16; 64],
    scan_index: &mut usize,
    non_zero_count: &mut u8,
    non_zero_mask: &mut u64,
    scan_to_raster: &[u8; 64],
    base_offset: u64,
    code_position: usize,
) -> Result<(usize, i16), DecodeError> {
    let (run, level) = match code {
        DecodedAcCode::EndOfBlock => {
            return Err(unexpected_end_of_block_error(base_offset, code_position));
        }
        DecodedAcCode::Escape => {
            let run = read_bits(reader, 6, base_offset, SyntaxContext::Block)?;
            let level_position = reader.position();
            let raw_level = read_bits(reader, 12, base_offset, SyntaxContext::Block)?;
            (
                u8::try_from(run).expect("six-bit run fits u8"),
                decode_escape_level(raw_level, base_offset, level_position)?,
            )
        }
        DecodedAcCode::RunLevel { run, level } => (run, level),
    };
    let raster_index = coefficient_raster_index_from_map(
        scan_index,
        run,
        scan_to_raster,
        0,
        base_offset,
        code_position,
    )?;
    if !QUANTIZED {
        coefficients[raster_index] = level;
    }
    if !QUANTIZED {
        *non_zero_mask |= 1_u64 << raster_index;
    }
    *non_zero_count += 1;
    Ok((raster_index, level))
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
        let code = read_decoded_ac_code(reader, base_offset, vlc_format);
        profiler.end(DecodeProfileStage::IntraAcVlc);
        if let Ok(code) = code {
            let code_bits = reader.position() - code_position;
            profiler.event(if code_bits <= 10 {
                DecodeProfileEvent::IntraAcPrimaryCode
            } else {
                DecodeProfileEvent::IntraAcLongCode
            });
            profiler.event(match code {
                DecodedAcCode::EndOfBlock => DecodeProfileEvent::IntraAcEndOfBlock,
                DecodedAcCode::Escape => DecodeProfileEvent::IntraAcEscape,
                DecodedAcCode::RunLevel { .. } => DecodeProfileEvent::IntraAcRunLevel,
            });
        }
        match code? {
            DecodedAcCode::EndOfBlock => {
                return Ok(IntraBlock {
                    dc,
                    coefficients,
                    non_zero_count,
                    next_bit_offset: reader.position(),
                });
            }
            DecodedAcCode::Escape => {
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
            DecodedAcCode::RunLevel { run, level } => {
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
        }
    }
}

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[allow(clippy::too_many_arguments)]
fn decode_quantized_intra_ac_from_reader_profiled<Profiler: DecodeProfiler>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    dc: IntraDcCoefficient,
    vlc_format: IntraVlcFormat,
    scan: CoefficientScan,
    dc_precision: crate::IntraDcPrecision,
    quantizer_scale: i32,
    weights: &[u8; 64],
    profiler: &mut Profiler,
) -> Result<FusedIntraBlock, DecodeError> {
    profiler.begin(DecodeProfileStage::IntraCoefficientBlockClear);
    let dc_multiplier = 8_i32 >> dc_precision.syntax_value();
    let reconstructed_dc = (i32::from(dc.value) * dc_multiplier).clamp(-2048, 2047);
    let mut coefficients = [0_i16; 64];
    coefficients[0] = i16::try_from(reconstructed_dc).expect("clamped coefficient fits i16");
    profiler.end(DecodeProfileStage::IntraCoefficientBlockClear);
    let mut sum = reconstructed_dc;
    let mut non_zero_count = u8::from(dc.value != 0);
    let mut scan_index = 1_usize;

    loop {
        let code_position = reader.position();
        profiler.begin(DecodeProfileStage::IntraAcVlc);
        let code = read_decoded_ac_code(reader, base_offset, vlc_format);
        profiler.end(DecodeProfileStage::IntraAcVlc);
        if let Ok(code) = code {
            let code_bits = reader.position() - code_position;
            profiler.event(if code_bits <= 10 {
                DecodeProfileEvent::IntraAcPrimaryCode
            } else {
                DecodeProfileEvent::IntraAcLongCode
            });
            profiler.event(match code {
                DecodedAcCode::EndOfBlock => DecodeProfileEvent::IntraAcEndOfBlock,
                DecodedAcCode::Escape => DecodeProfileEvent::IntraAcEscape,
                DecodedAcCode::RunLevel { .. } => DecodeProfileEvent::IntraAcRunLevel,
            });
        }
        let (run, level) = match code? {
            DecodedAcCode::EndOfBlock => {
                if sum & 1 == 0 {
                    let coefficient = &mut coefficients[63];
                    *coefficient = if *coefficient & 1 == 0 {
                        *coefficient + 1
                    } else {
                        *coefficient - 1
                    };
                }
                return Ok(FusedIntraBlock {
                    coefficients: InverseQuantizedIntraBlock { coefficients },
                    non_zero_count,
                });
            }
            DecodedAcCode::Escape => {
                profiler.begin(DecodeProfileStage::IntraAcPayload);
                let payload = (|| {
                    let run = read_bits(reader, 6, base_offset, SyntaxContext::Block)?;
                    let level_position = reader.position();
                    let raw_level = read_bits(reader, 12, base_offset, SyntaxContext::Block)?;
                    let level = decode_escape_level(raw_level, base_offset, level_position)?;
                    Ok::<_, DecodeError>((u8::try_from(run).expect("six-bit run fits u8"), level))
                })();
                profiler.end(DecodeProfileStage::IntraAcPayload);
                payload?
            }
            DecodedAcCode::RunLevel { run, level } => (run, level),
        };

        profiler.begin(DecodeProfileStage::IntraCoefficientPlacement);
        let placement =
            coefficient_raster_index(&mut scan_index, run, scan, 1, base_offset, code_position);
        profiler.end(DecodeProfileStage::IntraCoefficientPlacement);
        let raster_index = placement?;
        let reconstructed =
            (i32::from(level) * i32::from(weights[raster_index]) * quantizer_scale * 2 / 32)
                .clamp(-2048, 2047);
        coefficients[raster_index] =
            i16::try_from(reconstructed).expect("clamped coefficient fits i16");
        sum += reconstructed;
        non_zero_count += 1;
    }
}

#[cfg(any(target_os = "espidf", test))]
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

#[cfg(test)]
#[allow(clippy::inline_always)]
#[inline(always)]
fn peek_packed_ac_match(
    reader: &BitReader<'_>,
    vlc_format: IntraVlcFormat,
) -> Option<(u16, u8, AcCode)> {
    peek_packed_ac_match_impl::<false>(reader, vlc_format)
}

#[cfg(any(target_os = "espidf", test))]
#[allow(clippy::inline_always)]
#[inline(always)]
fn peek_packed_ac_match_impl<const FAST_WINDOW: bool>(
    reader: &BitReader<'_>,
    vlc_format: IntraVlcFormat,
) -> Option<(u16, u8, AcCode)> {
    let (window, packed) = peek_packed_ac_raw_impl::<FAST_WINDOW>(reader, vlc_format)?;
    let (bit_len, code) = unpack_ac_match(packed);
    Some((window, bit_len, code))
}

#[cfg(any(target_os = "espidf", test))]
#[allow(clippy::inline_always)]
#[inline(always)]
fn peek_packed_ac_raw_impl<const FAST_WINDOW: bool>(
    reader: &BitReader<'_>,
    vlc_format: IntraVlcFormat,
) -> Option<(u16, u16)> {
    if !FAST_WINDOW && reader.remaining() < 16 {
        return None;
    }
    let window = if FAST_WINDOW {
        reader.peek_u16_wide_validated()
    } else {
        reader.peek_u16_validated()
    };
    Some((window, lookup_packed_ac_window(window, vlc_format)?))
}

#[cfg(any(target_os = "espidf", feature = "fused-coefficients", test))]
#[allow(clippy::inline_always)]
#[inline(always)]
fn lookup_packed_ac_window(window: u16, vlc_format: IntraVlcFormat) -> Option<u16> {
    let lookup = match vlc_format {
        IntraVlcFormat::Default => &DEFAULT_AC_PACKED,
        IntraVlcFormat::Alternate => &ALTERNATE_AC_PACKED,
    };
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
    Some(packed)
}

#[cfg(test)]
#[allow(clippy::inline_always)]
#[inline(always)]
fn read_packed_ac_match(reader: &mut BitReader<'_>, vlc_format: IntraVlcFormat) -> Option<AcCode> {
    let (_, bit_len, code) = peek_packed_ac_match(reader, vlc_format)?;
    reader.advance_validated(bit_len);
    Some(code)
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[cfg_attr(target_os = "espidf", inline(always))]
fn read_decoded_ac_code(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<DecodedAcCode, DecodeError> {
    read_decoded_ac_code_impl::<false>(reader, base_offset, vlc_format)
}

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
#[cfg_attr(target_os = "espidf", inline(always))]
fn read_decoded_ac_code_impl<const FAST_WINDOW: bool>(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<DecodedAcCode, DecodeError> {
    #[cfg(target_os = "espidf")]
    if let Some((window, bit_len, code)) =
        peek_packed_ac_match_impl::<FAST_WINDOW>(reader, vlc_format)
    {
        reader.advance_validated(bit_len);
        return Ok(match code {
            AcCode::EndOfBlock => DecodedAcCode::EndOfBlock,
            AcCode::Escape => DecodedAcCode::Escape,
            AcCode::RunLevel { run, level } => {
                let negative = if bit_len < 16 {
                    let negative = window & (0x8000_u16 >> bit_len) != 0;
                    reader.advance_validated(1);
                    negative
                } else {
                    read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0
                };
                DecodedAcCode::RunLevel {
                    run,
                    level: if negative {
                        -i16::from(level)
                    } else {
                        i16::from(level)
                    },
                }
            }
        });
    }

    #[cfg(target_os = "espidf")]
    let code = read_ac_code_checked(reader, base_offset, vlc_format)?;
    #[cfg(not(target_os = "espidf"))]
    let code = read_ac_code(reader, base_offset, vlc_format)?;
    Ok(match code {
        AcCode::EndOfBlock => DecodedAcCode::EndOfBlock,
        AcCode::Escape => DecodedAcCode::Escape,
        AcCode::RunLevel { run, level } => {
            let negative = read_bits(reader, 1, base_offset, SyntaxContext::Block)? != 0;
            DecodedAcCode::RunLevel {
                run,
                level: if negative {
                    -i16::from(level)
                } else {
                    i16::from(level)
                },
            }
        }
    })
}

#[cfg(not(target_os = "espidf"))]
fn read_ac_code(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<AcCode, DecodeError> {
    read_ac_code_checked(reader, base_offset, vlc_format)
}

#[cold]
#[inline(never)]
fn read_ac_code_checked(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    vlc_format: IntraVlcFormat,
) -> Result<AcCode, DecodeError> {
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
) -> Result<usize, DecodeError> {
    let raster_index = coefficient_raster_index(
        scan_index,
        run,
        scan,
        minimum_index,
        base_offset,
        code_position,
    )?;
    coefficients[raster_index] = level;
    Ok(raster_index)
}

#[allow(clippy::too_many_arguments)]
fn coefficient_raster_index(
    scan_index: &mut usize,
    run: u8,
    scan: CoefficientScan,
    minimum_index: u32,
    base_offset: u64,
    code_position: usize,
) -> Result<usize, DecodeError> {
    coefficient_raster_index_from_map(
        scan_index,
        run,
        scan_to_raster(scan),
        minimum_index,
        base_offset,
        code_position,
    )
}

const fn scan_to_raster(scan: CoefficientScan) -> &'static [u8; 64] {
    match scan {
        CoefficientScan::ZigZag => &ZIGZAG_TO_RASTER,
        CoefficientScan::Alternate => &ALTERNATE_TO_RASTER,
    }
}

#[allow(clippy::too_many_arguments)]
fn coefficient_raster_index_from_map(
    scan_index: &mut usize,
    run: u8,
    scan_to_raster: &[u8; 64],
    minimum_index: u32,
    base_offset: u64,
    code_position: usize,
) -> Result<usize, DecodeError> {
    let coefficient_index = *scan_index + usize::from(run);
    if coefficient_index >= 64 {
        return Err(coefficient_index_error(
            base_offset,
            code_position,
            minimum_index,
            coefficient_index,
        ));
    }
    let raster_index = usize::from(scan_to_raster[coefficient_index]);
    *scan_index = coefficient_index + 1;
    Ok(raster_index)
}

#[cold]
#[inline(never)]
fn unexpected_end_of_block_error(base_offset: u64, code_position: usize) -> DecodeError {
    MalformedError {
        position: StreamPosition::from_relative_bits(base_offset, code_position),
        context: SyntaxContext::Block,
        kind: MalformedKind::ZeroValue {
            field: SyntaxField::DctCoefficient,
        },
    }
    .into()
}

#[cold]
#[inline(never)]
fn coefficient_index_error(
    base_offset: u64,
    code_position: usize,
    minimum_index: u32,
    coefficient_index: usize,
) -> DecodeError {
    MalformedError {
        position: StreamPosition::from_relative_bits(base_offset, code_position),
        context: SyntaxContext::Block,
        kind: MalformedKind::ValueOutOfRange {
            field: SyntaxField::DctCoefficientIndex,
            minimum: minimum_index,
            maximum: 63,
            actual: u32::try_from(coefficient_index).unwrap_or(u32::MAX),
        },
    }
    .into()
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
mod packed_non_intra_tests {
    use alloc::vec;

    use super::{
        NonIntraBlock, decode_non_intra_block_into_from_reader,
        decode_quantized_default_matrix_non_intra_block_into_from_reader,
        decode_quantized_non_intra_block_into_from_reader,
    };
    use crate::{
        BitReader, CoefficientScan, NonIntraQuantizerMatrix, QuantizerScaleType,
        inverse_quantize_non_intra_block,
    };

    #[test]
    fn packed_fast_loop_matches_scalar_for_signed_run_and_escape_coefficients() {
        let mut bytes = vec![0_u8; 192];
        let mut bit_position = 0;
        for (code, width) in [
            (0b01000, 5),   // first coefficient: run 0, level +2
            (0b111, 3),     // run 0, level -1
            (0b0110, 4),    // run 1, level +1
            (0b01000, 5),   // run 0, level +2
            (0b01011, 5),   // run 2, level -1
            (0b00_0001, 6), // escape
            (0, 6),         // escape run 0
            (5, 12),        // escape level +5
            (0b10, 2),      // end of block
        ] {
            for shift in (0..width).rev() {
                let bit = (code >> shift) & 1;
                bytes[bit_position / 8] |= u8::from(bit != 0) << (7 - bit_position % 8);
                bit_position += 1;
            }
        }

        for scan in [CoefficientScan::ZigZag, CoefficientScan::Alternate] {
            for (linear_default, default_matrix, matrix, scale_type) in [
                (
                    true,
                    true,
                    NonIntraQuantizerMatrix::DEFAULT,
                    QuantizerScaleType::Linear,
                ),
                (
                    false,
                    true,
                    NonIntraQuantizerMatrix::DEFAULT,
                    QuantizerScaleType::NonLinear,
                ),
                (
                    false,
                    false,
                    NonIntraQuantizerMatrix::from_raster_order([17; 64]).unwrap(),
                    QuantizerScaleType::NonLinear,
                ),
            ] {
                let mut scalar_reader = BitReader::new(&bytes);
                let mut scalar = NonIntraBlock::empty();
                decode_non_intra_block_into_from_reader(&mut scalar_reader, scan, 0, &mut scalar)
                    .unwrap();
                for scale_code in 1..=31 {
                    let expected =
                        inverse_quantize_non_intra_block(&scalar, scale_code, &matrix, scale_type)
                            .unwrap();

                    let mut packed_reader = BitReader::new(&bytes);
                    let mut packed = NonIntraBlock::empty();
                    let result = if linear_default {
                        decode_quantized_non_intra_block_into_from_reader::<true>(
                            &mut packed_reader,
                            scan,
                            0,
                            &mut packed,
                            scale_type.resolve(scale_code).unwrap(),
                            scale_code,
                            matrix.raster_order(),
                        )
                    } else if default_matrix {
                        decode_quantized_default_matrix_non_intra_block_into_from_reader(
                            &mut packed_reader,
                            scan,
                            0,
                            &mut packed,
                            scale_type.resolve(scale_code).unwrap(),
                        )
                    } else {
                        decode_quantized_non_intra_block_into_from_reader::<false>(
                            &mut packed_reader,
                            scan,
                            0,
                            &mut packed,
                            scale_type.resolve(scale_code).unwrap(),
                            scale_code,
                            matrix.raster_order(),
                        )
                    };
                    result.unwrap();
                    assert_eq!(packed.coefficients, expected.coefficients);
                    assert_eq!(packed.non_zero_count, scalar.non_zero_count);
                    assert_eq!(packed_reader.position(), scalar_reader.position());
                    assert_eq!(packed.next_bit_offset, scalar.next_bit_offset);
                }
            }
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::{
        ALTERNATE_AC_LOOKUP, ALTERNATE_AC_TABLE, AcCode, DEFAULT_AC_LOOKUP, DEFAULT_AC_TABLE,
        PACKED_AC_ESCAPE, lookup_packed_ac_window,
    };
    use crate::BitReader;

    use super::read_packed_ac_match;
    use crate::IntraVlcFormat;

    #[test]
    fn default_codes_after_short_prefix_have_nonzero_level_or_escape() {
        for prefix in 0_u16..=0x7fff {
            if let Some(packed) = lookup_packed_ac_window(prefix, IntraVlcFormat::Default) {
                assert!(packed & PACKED_AC_ESCAPE != 0 || packed & (0x3f << 9) != 0);
            }
        }
    }

    #[test]
    fn direct_01_codes_match_scalar_table_for_every_prefix() {
        for prefix in 0x4000_u16..=0x7fff {
            let bytes = prefix.to_be_bytes();
            let mut reader = BitReader::new(&bytes);
            let code = DEFAULT_AC_TABLE.read(&mut reader).unwrap();
            let (expected, bits, sign) = if prefix & 0x2000 != 0 {
                (AcCode::RunLevel { run: 1, level: 1 }, 3, 0x1000)
            } else if prefix & 0x1000 == 0 {
                (AcCode::RunLevel { run: 0, level: 2 }, 4, 0x0800)
            } else {
                (AcCode::RunLevel { run: 2, level: 1 }, 4, 0x0800)
            };
            assert_eq!(code, expected);
            assert_eq!(reader.position(), bits);
            assert_eq!(prefix & sign != 0, prefix & (0x8000 >> bits) != 0);
        }
    }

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

#[cfg(test)]
mod fused_intra_tests {
    use alloc::vec::Vec;

    use super::{
        decode_intra_block_with_options_from_reader_profiled,
        decode_quantized_intra_block_from_reader_profiled,
    };
    use crate::{
        BitReader, CoefficientScan, IntraDcComponent, IntraQuantizationSettings,
        IntraQuantizerMatrix, IntraVlcFormat, NoopDecodeProfiler, PictureBlockCodingOptions,
        QuantizerScaleType, inverse_quantize_intra_block,
    };

    #[derive(Default)]
    struct FixtureBits {
        bytes: Vec<u8>,
        bit_len: usize,
    }

    impl FixtureBits {
        fn push(&mut self, value: u32, width: u8) {
            for shift in (0..width).rev() {
                if self.bit_len.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if ((value >> shift) & 1) != 0 {
                    self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
                }
                self.bit_len += 1;
            }
        }

        fn finish_padded(mut self) -> Vec<u8> {
            while !self.bit_len.is_multiple_of(8) {
                self.push(0, 1);
            }
            self.bytes
        }
    }

    fn assert_matches_scalar(
        payload: &[u8],
        options: PictureBlockCodingOptions,
        scale_type: QuantizerScaleType,
        scale_code: u8,
        matrix: &IntraQuantizerMatrix,
    ) {
        let mut scalar_reader = BitReader::new(payload);
        let mut fused_reader = scalar_reader;
        let mut scalar_predictors = [128; 3];
        let mut fused_predictors = scalar_predictors;
        let scalar = decode_intra_block_with_options_from_reader_profiled(
            &mut scalar_reader,
            400,
            IntraDcComponent::Luma,
            &mut scalar_predictors,
            options,
            &mut NoopDecodeProfiler,
        )
        .expect("fixture must decode through the scalar path");
        let expected = inverse_quantize_intra_block(
            &scalar,
            scale_code,
            IntraQuantizationSettings {
                matrix,
                scale_type,
                dc_precision: options.dc_precision,
            },
        )
        .expect("fixture quantizer scale must be valid");
        let actual = decode_quantized_intra_block_from_reader_profiled(
            &mut fused_reader,
            400,
            IntraDcComponent::Luma,
            &mut fused_predictors,
            options,
            scale_type
                .resolve(scale_code)
                .expect("fixture quantizer scale must be valid"),
            matrix.raster_order(),
            &mut NoopDecodeProfiler,
        )
        .expect("fixture must decode through the fused path");

        assert_eq!(actual.coefficients, expected);
        assert_eq!(actual.non_zero_count, scalar.non_zero_count);
        assert_eq!(fused_reader.position(), scalar_reader.position());
        assert_eq!(fused_predictors, scalar_predictors);
    }

    #[test]
    fn fused_intra_decode_and_quantization_matches_scalar_reference() {
        let mut default = FixtureBits::default();
        default.push(0b100, 3); // Table B.12: luma DC size zero.
        default.push(0b0100, 4); // Table B.14: run zero, level two.
        default.push(0, 1); // Positive.
        default.push(0b0101, 4); // Table B.14: run two, level one.
        default.push(1, 1); // Negative.
        default.push(0b00_0001, 6); // Table B.14: escape.
        default.push(3, 6);
        default.push(0x801, 12); // Negative saturation boundary.
        default.push(0b10, 2); // Table B.14: end of block.
        assert_matches_scalar(
            &default.finish_padded(),
            PictureBlockCodingOptions::DEFAULT,
            QuantizerScaleType::Linear,
            31,
            &IntraQuantizerMatrix::DEFAULT,
        );

        let mut alternate = FixtureBits::default();
        alternate.push(0b100, 3); // Table B.12: luma DC size zero.
        alternate.push(0b10, 2); // Table B.15: run zero, level one.
        alternate.push(0, 1); // Positive.
        alternate.push(0b00_0001, 6); // Table B.15: escape.
        alternate.push(7, 6);
        alternate.push(0x7ff, 12); // Positive saturation boundary.
        alternate.push(0b0110, 4); // Table B.15: end of block.
        assert_matches_scalar(
            &alternate.finish_padded(),
            PictureBlockCodingOptions {
                vlc_format: IntraVlcFormat::Alternate,
                scan: CoefficientScan::Alternate,
                ..PictureBlockCodingOptions::DEFAULT
            },
            QuantizerScaleType::NonLinear,
            25,
            &IntraQuantizerMatrix::DEFAULT,
        );
    }
}
