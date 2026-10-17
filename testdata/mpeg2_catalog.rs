//! MPEG-2 fixtures and independent expected results.
//!
//! Manual streams use independent bit packing from ITU-T H.262 (02/2000).
//! They are project-authored redistributable fixtures. Recipes give applicable
//! clauses and construction details. Tool-generated streams are synthetic and
//! redistributable; commands below use the encoder only as a black box.
//! SHA-256 values cover decoded hexadecimal bytes or complete binary inputs.
//! Frame/output digests cover visible, presentation-order planar Y, Cb, Cr bytes.
//! Manual recipes: testdata/generated/recipes/{intra-streaming-pictures,
//! field-pictures, progressive-p-pictures, progressive-b-pictures,
//! header-trace-progressive-intra}.md.

use PictureCodingType::{B, I, P};
use PictureStructure::{BottomField, TopField};
use dvd_p4_mpeg2::{PictureCodingType, PictureStructure, StreamPosition};

/// GOP index, coding type, temporal reference, and optional field parity.
pub type Picture = (u32, PictureCodingType, u16, Option<PictureStructure>);

pub struct Fixture {
    pub path: &'static str,
    pub sha256: &'static str,
    pub coded: &'static [Picture],
    pub expected: Expected,
}

pub enum Expected {
    HeadersOnly,
    Decoded {
        dimensions: (u16, u16),
        frames: &'static [(Picture, Option<&'static str>)],
        sha256: Option<&'static str>,
    },
    Rejected(Rejection, StreamPosition),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rejection {
    MissingMacroblocks,
    OverlappingSlice,
    NonZeroPadding,
    IncompleteBlock,
}

pub const FIXTURES: &[Fixture] = &[
    // supported_subset_expectation: one complete I frame from adjacent top-I and bottom-I fields; one field-local slice and neutral DC-only macroblock per field
    // source_recipe: literal recipe in testdata/generated/recipes/field-pictures.md
    // expected_result: all 768 visible Y Cb and Cr samples equal 128; exactly one complete frame event
    Fixture {
        path: "testdata/generated/streams/field-i-i-16x32.hex",
        sha256: "ef28594fe6e93c554001dc890b608f1e4eb50cbfca8e2fc77b9230b5fb65207d",
        coded: &[(0, I, 0, Some(TopField)), (0, I, 0, Some(BottomField))],
        expected: Expected::Decoded {
            dimensions: (16, 32),
            frames: &[(
                (0, I, 0, None),
                Some("7f3e5e4e65eca4390e9242558012bc9bdad133d7ac9f6aed53fa156a2288f73b"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: one I/I field pair; every intra macroblock carries a zero implicit field-based concealment vector, parity selector, and marker; vectors are syntax-only during intact decoding
    // source_recipe: literal recipe in testdata/generated/recipes/field-pictures.md
    // expected_result: all 768 visible Y Cb and Cr samples equal 128; concealment vectors do not form predictions; exactly one complete frame event
    Fixture {
        path: "testdata/generated/streams/field-i-i-concealment-16x32.hex",
        sha256: "400785016dcd4fd3fc854180de4b9776f02441b1f18c8a19f449f0d4d7a19103",
        coded: &[(0, I, 0, Some(TopField)), (0, I, 0, Some(BottomField))],
        expected: Expected::Decoded {
            dimensions: (16, 32),
            frames: &[(
                (0, I, 0, None),
                Some("7f3e5e4e65eca4390e9242558012bc9bdad133d7ac9f6aed53fa156a2288f73b"),
            )],
            sha256: Some("7f3e5e4e65eca4390e9242558012bc9bdad133d7ac9f6aed53fa156a2288f73b"),
        },
    },
    // supported_subset_expectation: one I/I anchor followed by one P/P dual-prime anchor; zero encoded vectors; literal dmvector values cancel parity offsets; one field-local slice per field
    // source_recipe: literal recipe in testdata/generated/recipes/field-pictures.md
    // expected_result: I frame alternates 128/160 field rows; dual-prime P frame alternates 144/152 field rows; exactly two complete frame events
    Fixture {
        path: "testdata/generated/streams/field-p-p-dual-prime-16x32.hex",
        sha256: "a282e1fbceeb1f6065aec2178b250d1c79376807c65575f383f8ee01ad20c532",
        coded: &[
            (0, I, 0, Some(TopField)),
            (0, I, 0, Some(BottomField)),
            (0, P, 1, Some(TopField)),
            (0, P, 1, Some(BottomField)),
        ],
        expected: Expected::Decoded {
            dimensions: (16, 32),
            frames: &[
                (
                    (0, I, 0, None),
                    Some("1b0cc0b635d81a990bf53bb048e3af007f908fa931d096e303d72b1e5cbadb19"),
                ),
                (
                    (0, P, 1, None),
                    Some("c29fb4cb41675c6b6df27fe5f4ea75607326a573967e709b30d5b21b9d30fda1"),
                ),
            ],
            sha256: Some("1b728556b8a46b1673ad2f79a7d8d845aa50a142a0dcdba96dcc37a96b62405b"),
        },
    },
    // supported_subset_expectation: Main Profile/Main Level progressive 720x576 4:2:0 default matrices; one intra frame header and slice header
    Fixture {
        path: "testdata/generated/streams/header-trace-progressive-intra.hex",
        sha256: "f2ee903df5c447f03545a9bfc5fa20bf4423bc858917c11a413401cd1a64b2c2",
        coded: &[(0, I, 0, None)],
        expected: Expected::HeadersOnly,
    },
    // supported_subset_expectation: one complete progressive I frame; sequence-header custom intra matrix; one slice and one macroblock
    // expected_result: first eight samples of top eight Y rows are 197 187 167 142 114 89 69 59; all other samples equal 128
    Fixture {
        path: "testdata/generated/streams/intra-16x16-custom-matrix.hex",
        sha256: "f3e3f945c030be3bb8df1a6a7cfb96d31959909b782af9d2c28d7c21b9caf7c5",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[(
                (0, I, 0, None),
                Some("1b2dcef218c5d81f169c30718e85e58030a6ac869a8bde29cc50e116f9c0ba56"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: one complete progressive I frame; one slice and one neutral DC-only macroblock
    // expected_result: all 384 allocated Y Cb and Cr samples equal 128
    Fixture {
        path: "testdata/generated/streams/intra-16x16-gray.hex",
        sha256: "dcf318db8825965fc4f190b592bff55116256b00a25789b7bcb34905a2df14a2",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[(
                (0, I, 0, None),
                Some("f83545d43c6939ec393b6b8310959b6174fd764b08a12fc22d908408a7e6a43e"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: two complete progressive I frames; picture-level common intra matrix persists into the second picture; non-linear quantizer scale
    // Both frames use the independent sample rows in recipes/intra-streaming-pictures.md.
    // Source: fixture-local bit accumulator with literal H.262 (02/2000) syntax and VLC values.
    // source_recipe: two 16x16 progressive I pictures with a common intra picture-level matrix update, non-linear scale code 25, and temporal references zero and one
    // expected_result: each frame has independently documented luma rows from inverse-quantized coefficient 512 plus mismatch control; all other samples equal 128
    Fixture {
        path: "testdata/generated/streams/intra-16x16-picture-quantization.hex",
        sha256: "6afe4dd64e847002ce8701e19e56217bb66990c8278ce43a1e02d70758be18ef",
        coded: &[(0, I, 0, None), (0, I, 1, None)],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[
                (
                    (0, I, 0, None),
                    Some("7589cfd19751f77852501994edc066fd61a38791d99b7ddd5958555f1f6ec88e"),
                ),
                (
                    (0, I, 1, None),
                    Some("7589cfd19751f77852501994edc066fd61a38791d99b7ddd5958555f1f6ec88e"),
                ),
            ],
            sha256: None,
        },
    },
    // supported_subset_expectation: one complete progressive I frame; four DC-only macroblocks in three slices
    // source_recipe: 32x32 multislice fixture with sequence dimensions independently repacked as 18x18
    // expected_result: visible samples follow the documented 18x18 Y and 9x9 Cb/Cr runs; coded right and bottom padding excluded
    Fixture {
        path: "testdata/generated/streams/intra-18x18-padded.hex",
        sha256: "cb9785a80cb2196aea6ca331a10f2a3fadcbba99487c6d0ce2277d9f7f8672f3",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (18, 18),
            frames: &[(
                (0, I, 0, None),
                Some("f44751ff3615094b4967c9b63596a37e00b5ab63137c8ffa93aa8968f95f4efb"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: one complete progressive 4:2:0 frame I picture exercising alternate_scan=1 with AC-rich blocks
    // generator_name: FFmpeg lavfi and mpeg2video used as a black-box base generator, followed by an independently specified H.262 picture-coding flag patch
    // generator_version: FFmpeg 8.1.1; manual patch not applicable
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=32x32:rate=25 -frames:v 1 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 500k -maxrate:v 500k -minrate:v 500k -bufsize:v 1835008 -f mpeg2video -y /tmp/intra-32x32-normal-base.m2v; at picture_coding_extension byte offset 45 replace 0x41 with 0x45 to set only alternate_scan; append hexadecimal sequence_end_code 00 00 01 b7
    Fixture {
        path: "testdata/generated/streams/intra-32x32-alternate-scan.m2v",
        sha256: "c4ec5c1da00860853e5ea98a2e5d8494deadaca3dd806bd33b32d45926457df9",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[((0, I, 0, None), None)],
            sha256: Some("9d811c860227b8ca4a0d76a98ed8ff8478fdf06299729db768cceedf8a8aa187"),
        },
    },
    // supported_subset_expectation: one complete progressive 4:2:0 frame I picture exercising intra_vlc_format=1 with AC-rich blocks
    // generator_name: FFmpeg lavfi testsrc2 and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=32x32:rate=25 -frames:v 1 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 500k -maxrate:v 500k -minrate:v 500k -bufsize:v 1835008 -intra_vlc 1 -f mpeg2video -y /tmp/intra-32x32-alternate-vlc-base.m2v; append hexadecimal sequence_end_code 00 00 01 b7 to testdata/generated/streams/intra-32x32-alternate-vlc.m2v
    Fixture {
        path: "testdata/generated/streams/intra-32x32-alternate-vlc.m2v",
        sha256: "90335242e4eb6c254972252ec2751d424e35f1a07f52957cbd7163250a9cfa3c",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[((0, I, 0, None), None)],
            sha256: Some("3934aeaac3704a24bd7c389813d62b3734ec9592acf77491592ce9f813f7909f"),
        },
    },
    // supported_subset_expectation: address 0 is followed by a row-1 slice beginning at address 2, leaving address 1 uncovered
    // expected_result: typed missing-macroblock coverage error and no frame emission
    Fixture {
        path: "testdata/generated/malformed/intra-32x32-coverage-gap.hex",
        sha256: "3a961973aa2c86c4c1f8baf5bb514f32207f82c929aaae259a76698ff5244a72",
        coded: &[(0, I, 0, None)],
        expected: Expected::Rejected(
            Rejection::MissingMacroblocks,
            StreamPosition {
                byte_offset: 54,
                bit_offset: 6,
            },
        ),
    },
    // supported_subset_expectation: one complete progressive 4:2:0 frame I picture exercising 10-bit intra DC precision and nonzero luma and chroma DC predictor differentials
    // expected_result: all 1024 visible Y samples equal 100, all 256 Cb samples equal 110, and all 256 Cr samples equal 120
    // generator_name: FFmpeg lavfi geq and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i 'nullsrc=size=32x32:rate=25,format=yuv420p,geq=lum=100:cb=110:cr=120' -frames:v 1 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 500k -maxrate:v 500k -minrate:v 500k -bufsize:v 1835008 -intra_dc_precision 2 -f mpeg2video -y /tmp/intra-32x32-dc-precision-10-base.m2v; append hexadecimal sequence_end_code 00 00 01 b7 to testdata/generated/streams/intra-32x32-dc-precision-10.m2v
    Fixture {
        path: "testdata/generated/streams/intra-32x32-dc-precision-10.m2v",
        sha256: "6cf2f8d9fea87354955b8f773a30a12061669f29f60609340cac521ffc3f8c31",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[(
                (0, I, 0, None),
                Some("9ed519a70c7d4cfc1310832b23ebc6526fa6ac5725adc0f88a961407c8637d10"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: one complete progressive 4:2:0 frame I picture exercising 11-bit intra DC precision and nonzero luma and chroma DC predictor differentials
    // expected_result: all 1024 visible Y samples equal 100, all 256 Cb samples equal 110, and all 256 Cr samples equal 120
    // generator_name: FFmpeg lavfi geq and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i 'nullsrc=size=32x32:rate=25,format=yuv420p,geq=lum=100:cb=110:cr=120' -frames:v 1 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 500k -maxrate:v 500k -minrate:v 500k -bufsize:v 1835008 -intra_dc_precision 3 -f mpeg2video -y /tmp/intra-32x32-dc-precision-11-base.m2v; append hexadecimal sequence_end_code 00 00 01 b7 to testdata/generated/streams/intra-32x32-dc-precision-11.m2v
    Fixture {
        path: "testdata/generated/streams/intra-32x32-dc-precision-11.m2v",
        sha256: "ffbc41db9eb664b0c1c7da0b29e34e3ba39d1d793a93c9c32bd397aab31420d8",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[(
                (0, I, 0, None),
                Some("9ed519a70c7d4cfc1310832b23ebc6526fa6ac5725adc0f88a961407c8637d10"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: one complete progressive 4:2:0 frame I picture exercising 9-bit intra DC precision and nonzero luma and chroma DC predictor differentials
    // expected_result: all 1024 visible Y samples equal 100, all 256 Cb samples equal 110, and all 256 Cr samples equal 120
    // generator_name: FFmpeg lavfi geq and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i 'nullsrc=size=32x32:rate=25,format=yuv420p,geq=lum=100:cb=110:cr=120' -frames:v 1 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 500k -maxrate:v 500k -minrate:v 500k -bufsize:v 1835008 -intra_dc_precision 1 -f mpeg2video -y /tmp/intra-32x32-dc-precision-9-base.m2v; append hexadecimal sequence_end_code 00 00 01 b7 to testdata/generated/streams/intra-32x32-dc-precision-9.m2v
    Fixture {
        path: "testdata/generated/streams/intra-32x32-dc-precision-9.m2v",
        sha256: "722059f997f22f2a30d9acb83f78c7aec6cbc32c1908d72c6789bc590e5504ea",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[(
                (0, I, 0, None),
                Some("9ed519a70c7d4cfc1310832b23ebc6526fa6ac5725adc0f88a961407c8637d10"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: first slice completes address 0; later address-1 slice has a one bit in start-code padding
    // expected_result: typed nonzero-padding slice error and no frame emission
    Fixture {
        path: "testdata/generated/malformed/intra-32x32-malformed-later-slice.hex",
        sha256: "373d012ff1af0dfb7e412d77c19826f1cc1e0b92a6b2a714d3aeff23b1bb9058",
        coded: &[(0, I, 0, None)],
        expected: Expected::Rejected(
            Rejection::NonZeroPadding,
            StreamPosition {
                byte_offset: 61,
                bit_offset: 5,
            },
        ),
    },
    // supported_subset_expectation: one complete progressive I frame; four DC-only macroblocks in three slices
    // expected_result: macroblock samples Y/Cb/Cr are 100/110/120, 128/128/128, 100/110/120, 100/110/120 in raster order
    Fixture {
        path: "testdata/generated/streams/intra-32x32-multislice.hex",
        sha256: "f8ccf687872bed2141ad74011109bf832a4d2d033d01ff52a08082a208b20633",
        coded: &[(0, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[(
                (0, I, 0, None),
                Some("89d455a0633018eb0833df2b24ead1506ccb840d4a5541d78fced18aa38a8aa7"),
            )],
            sha256: None,
        },
    },
    // supported_subset_expectation: two row-0 slices both begin at address 0
    // expected_result: typed overlapping-slice coverage error and no frame emission
    Fixture {
        path: "testdata/generated/malformed/intra-32x32-overlap.hex",
        sha256: "b9ed1e9fb67d608d054bf7e138c385561071b5b1c13d3241f4633e99718c0e5c",
        coded: &[(0, I, 0, None)],
        expected: Expected::Rejected(
            Rejection::OverlappingSlice,
            StreamPosition {
                byte_offset: 54,
                bit_offset: 6,
            },
        ),
    },
    // supported_subset_expectation: first slice completes address 0; later address-1 slice ends during its first luma AC VLC
    // expected_result: typed incomplete slice error and no frame emission
    Fixture {
        path: "testdata/generated/malformed/intra-32x32-truncated-later-slice.hex",
        sha256: "f9060813f33a7f4abaa49860ecd4cd82c63045a3e3165adbcd9d3a99f993ef15",
        coded: &[(0, I, 0, None)],
        expected: Expected::Rejected(
            Rejection::IncompleteBlock,
            StreamPosition {
                byte_offset: 55,
                bit_offset: 5,
            },
        ),
    },
    // supported_subset_expectation: three complete progressive 4:2:0 frame I pictures; frame DCT; normal scan and intra VLC; 8-bit DC precision; linear quantizer scale
    // generator_name: FFmpeg lavfi testsrc2 and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=720x480:rate=30000/1001 -frames:v 3 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 6000k -maxrate:v 9000k -bufsize:v 1835008 -f mpeg2video -y testdata/generated/streams/intra-720x480-ntsc.m2v; append hexadecimal bytes 00 00 01 b7
    Fixture {
        path: "testdata/generated/streams/intra-720x480-ntsc.m2v",
        sha256: "a3805b1dfc597c5e5daee6f75da807af36d917c35b94af8a8c30cdd1cd07120a",
        coded: &[(0, I, 0, None), (1, I, 0, None), (2, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (720, 480),
            frames: &[
                ((0, I, 0, None), None),
                ((1, I, 0, None), None),
                ((2, I, 0, None), None),
            ],
            sha256: Some("f7216245045ebe5684525aa380373bff5388bc9e54816d1faefd3d3d78b90dbc"),
        },
    },
    // supported_subset_expectation: three complete progressive 4:2:0 frame I pictures; frame DCT; normal scan and intra VLC; 8-bit DC precision; linear quantizer scale
    // generator_name: FFmpeg lavfi testsrc2 and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=720x576:rate=25 -frames:v 3 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 1 -bf 0 -b:v 6000k -maxrate:v 9000k -bufsize:v 1835008 -f mpeg2video -y testdata/generated/streams/intra-720x576-pal.m2v; append hexadecimal bytes 00 00 01 b7
    Fixture {
        path: "testdata/generated/streams/intra-720x576-pal.m2v",
        sha256: "df3f55f1a57b3f33d9ae7ea3283c4426c58b521142c309b95d7f4eb7d150e4d4",
        coded: &[(0, I, 0, None), (1, I, 0, None), (2, I, 0, None)],
        expected: Expected::Decoded {
            dimensions: (720, 576),
            frames: &[
                ((0, I, 0, None), None),
                ((1, I, 0, None), None),
                ((2, I, 0, None), None),
            ],
            sha256: Some("7142e8847ac59ecdba23cba100cb1fe7ba77e1a9602a4734b27d8f5633da9d23"),
        },
    },
    // supported_subset_expectation: progressive frame I P B B coded order; zero forward/backward vectors; bidirectional and backward-only B modes; delayed anchor flush at sequence end
    // source_recipe: append literal progressive P and B picture, coding-extension, and slice fields to the independently packed neutral 16x16 I fixture
    // expected_result: all four visible frames contain 384 neutral samples equal to 128 and are emitted I0 B1 B2 P3
    Fixture {
        path: "testdata/generated/streams/progressive-b-16x16-ibbp.hex",
        sha256: "07704e5f2c12fba7ea7cc56deb6ec93fb1e22778d1fdcc3fcd70c6ba0e9058cb",
        coded: &[
            (0, I, 0, None),
            (0, P, 3, None),
            (0, B, 1, None),
            (0, B, 2, None),
        ],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[
                (
                    (0, I, 0, None),
                    Some("f83545d43c6939ec393b6b8310959b6174fd764b08a12fc22d908408a7e6a43e"),
                ),
                (
                    (0, B, 1, None),
                    Some("f83545d43c6939ec393b6b8310959b6174fd764b08a12fc22d908408a7e6a43e"),
                ),
                (
                    (0, B, 2, None),
                    Some("f83545d43c6939ec393b6b8310959b6174fd764b08a12fc22d908408a7e6a43e"),
                ),
                (
                    (0, P, 3, None),
                    Some("f83545d43c6939ec393b6b8310959b6174fd764b08a12fc22d908408a7e6a43e"),
                ),
            ],
            sha256: Some("9b597b9297048e5384369c82edb61b3bb5d3b847d2286c45b8a55afe4f813c0a"),
        },
    },
    // supported_subset_expectation: complete progressive 4:2:0 frame I and P pictures; intra macroblock in a P picture; picture-level common non-intra matrix download; matrix persistence; implicit-zero forward prediction and four coded luma residual blocks
    // expected_result: the I and intra-P frames are neutral 128; the final P frame is luma 130 and chroma 128 throughout after independently calculated non-intra inverse quantization and IDCT
    Fixture {
        path: "testdata/generated/streams/progressive-p-16x16-matrix-intra.hex",
        sha256: "26bf75476bfd43b5ef92864bd302e03196b04ef7868e316bb1e95eb7ab2c6934",
        coded: &[(0, I, 0, None), (0, P, 1, None), (0, P, 2, None)],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[
                ((0, I, 0, None), None),
                ((0, P, 1, None), None),
                (
                    (0, P, 2, None),
                    Some("89fc5a6ddbfcffde775eadaf84391669c6be58c18c60ae92cb2e8b2e4cf26917"),
                ),
            ],
            sha256: Some("9894be6358343a589d35642496af2917faaca5d5ad0772982d238ada459ec99f"),
        },
    },
    // supported_subset_expectation: complete progressive 4:2:0 frame I and P pictures; sequence-header common non-intra matrix download; picture-level common non-intra matrix replacement and persistence; implicit-zero forward prediction; coded_block_pattern 63 and all six residual blocks
    // expected_result: the I frame is neutral 128; the three P frames are respectively 134, 136, and 138 throughout Y, Cb, and Cr after independently calculated non-intra inverse quantization and DC-only IDCT
    Fixture {
        path: "testdata/generated/streams/progressive-p-16x16-sequence-matrix-chroma.hex",
        sha256: "d4e215f3e06ea58b83bef01ab34661766c4f44f1ecb2aea6750a0080e53c219d",
        coded: &[
            (0, I, 0, None),
            (0, P, 1, None),
            (0, P, 2, None),
            (0, P, 3, None),
        ],
        expected: Expected::Decoded {
            dimensions: (16, 16),
            frames: &[
                ((0, I, 0, None), None),
                ((0, P, 1, None), None),
                ((0, P, 2, None), None),
                (
                    (0, P, 3, None),
                    Some("c370790fdc5e1252f3d193a8bb63a0f525155196fcabe62258dcf6e82820c75f"),
                ),
            ],
            sha256: Some("e1e65584b94e849deae3d5f386a172b75c4b258e3fa569555fb044edfc6bea90"),
        },
    },
    // supported_subset_expectation: complete progressive 4:2:0 frame I and P pictures; forward f_code 2; nonzero motion residual; integer and negative half-pixel vectors; PMV carry and slice reset; nonzero chroma half-pixel phases
    // expected_result: the P frame uses vectors (+2,0), (-1,0), (0,0), and (-3,-3); exact independently constructed plane runs are documented in testdata/generated/recipes/progressive-p-pictures.md
    Fixture {
        path: "testdata/generated/streams/progressive-p-32x32-fcode2.hex",
        sha256: "18d1e93a0f8061d18a28239de125d54af23b46ff1bb068ddbdbb0c4cbf5f5978",
        coded: &[(0, I, 0, None), (0, P, 1, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[
                ((0, I, 0, None), None),
                (
                    (0, P, 1, None),
                    Some("fa2b72fabf7787216f780860aed68fe52d209a99f177e935fb7d6d2fefc0e21b"),
                ),
            ],
            sha256: Some("9c59f1e07bcd32a7e764e374a31acda4a17f4e1bf07c075b5e748ef9da46649f"),
        },
    },
    // supported_subset_expectation: complete progressive 4:2:0 frame I and P pictures; explicit positive and negative half-pixel vectors; PMV carry and slice reset; zero chroma vectors after truncation
    // expected_result: P luma rows 0-15 are fifteen 100s, two 114s, and fifteen 128s; row 16 is sixteen 100s, 107, and fifteen 114s; remaining rows are 100; chroma retains the reference quadrants
    Fixture {
        path: "testdata/generated/streams/progressive-p-32x32-motion.hex",
        sha256: "981a0b341f0a2fc118c2f9e88934078ee097a906083494db7b2ad3b6018c20a4",
        coded: &[(0, I, 0, None), (0, P, 1, None)],
        expected: Expected::Decoded {
            dimensions: (32, 32),
            frames: &[
                ((0, I, 0, None), None),
                (
                    (0, P, 1, None),
                    Some("6179a3b3fd67e322e87f2b5ab9b7b6d498b50b7984f7f815bf08be737f72800f"),
                ),
            ],
            sha256: Some("0b36c235cb5a1069b8e78bea1e03e517ea9fe703deb048b293f30e820e179fc3"),
        },
    },
    // supported_subset_expectation: three complete progressive 4:2:0 frame pictures; frame DCT; forward P prediction; skipped and residual-bearing inter macroblocks selected by the black-box encoder
    // generator_name: FFmpeg lavfi testsrc2 and mpeg2video encoder used only as a black-box generator
    // generator_version: 8.1.1
    // generator_arguments: /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=64x32:rate=25 -frames:v 3 -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main -g 3 -bf 0 -b:v 1000k -maxrate:v 2000k -bufsize:v 1835008 -f mpeg2video -y /tmp/dvd-p4-progressive-p-probe.m2v; represent with xxd -p -c 12; append hexadecimal bytes 00 00 01 b7
    Fixture {
        path: "testdata/generated/streams/progressive-p-64x32-ipp.hex",
        sha256: "423c6ac9dc2f94924410b481e16f4cbe239ea08759099e9ed63376ac4ec61f9e",
        coded: &[(0, I, 0, None), (0, P, 1, None), (0, P, 2, None)],
        expected: Expected::Decoded {
            dimensions: (64, 32),
            frames: &[
                ((0, I, 0, None), None),
                ((0, P, 1, None), None),
                ((0, P, 2, None), None),
            ],
            sha256: Some("6090237d4d74c4285ae165f2b290ecd5383831239ec4258d4863680c3e00fd75"),
        },
    },
];
