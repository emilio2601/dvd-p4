#![allow(
    dead_code,
    reason = "shared integration-test support is compiled separately for each test crate"
)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Component, Path, PathBuf},
};

use sha2::{Digest as _, Sha256};

use dvd_p4_mpeg2::StreamPosition;

const COMMON_FIELDS: &[&str] = &[
    "schema_version",
    "stream_path",
    "stream_encoding",
    "source_kind",
    "generator_name",
    "generator_version",
    "generator_binary_digest",
    "generator_arguments",
    "input_digest",
    "output_layout",
    "supported_subset_expectation",
    "coded_picture_order",
    "output_picture_order",
    "expected_video_events",
    "expected_error",
    "expected_error_position",
    "sample_evidence_order",
    "picture_count",
    "comparison_mode",
    "redistribution_classification",
];

const ALLOWED_FIELDS: &[&str] = &[
    "schema_version",
    "stream_path",
    "stream_encoding",
    "stream_sha256",
    "source_kind",
    "generator_name",
    "generator_version",
    "generator_binary_digest",
    "generator_arguments",
    "input_digest",
    "output_layout",
    "supported_subset_expectation",
    "coded_picture_order",
    "output_picture_order",
    "expected_video_events",
    "expected_error",
    "expected_error_position",
    "sample_evidence_order",
    "comparison_mode",
    "comparison_details",
    "redistribution_classification",
    "expected_trace",
    "expected_result",
    "expected_picture_sha256",
    "expected_final_picture_sha256",
    "hash_oracle",
    "hash_oracle_command",
    "oracle_name",
    "oracle_version",
    "oracle_binary_digest",
    "oracle_command",
    "oracle_output_sha256",
    "oracle_output_layout",
    "oracle_metrics",
    "decoder_output_sha256",
    "picture_count",
    "visible_dimensions",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaVersion {
    V3,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PictureIdentity {
    group: u32,
    coding_type: char,
    temporal_reference: u16,
    field: Option<char>,
}

impl PictureIdentity {
    pub fn group(&self) -> u32 {
        self.group
    }

    pub fn coding_type(&self) -> char {
        self.coding_type
    }

    pub fn temporal_reference(&self) -> u16 {
        self.temporal_reference
    }

    pub fn field(&self) -> Option<char> {
        self.field
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpectedVideoEvent {
    FormatChanged,
    Picture(PictureIdentity),
    EndOfSequence,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpectedDecodeErrorKind {
    None,
    NotApplicable,
    StreamMissingMacroblocks,
    StreamOverlappingSlice,
    IntraSliceNonZeroPadding,
    IntraSliceIncompleteBlock,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpectedDecodeError {
    pub kind: ExpectedDecodeErrorKind,
    pub position: Option<StreamPosition>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    fn parse(manifest: &Path, field: &str, value: &str) -> Self {
        assert!(
            value.len() == 64
                && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                && value.bytes().all(|byte| !byte.is_ascii_uppercase()),
            "{} has invalid {field}",
            manifest.display()
        );
        let mut bytes = [0_u8; 32];
        for (output, pair) in bytes.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
            *output = u8::from_str_radix(
                std::str::from_utf8(pair).expect("hexadecimal digest is ASCII"),
                16,
            )
            .expect("validated hexadecimal digest");
        }
        Self(bytes)
    }

    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamEncoding {
    Hex,
    Binary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisibleDimensions {
    pub width: u16,
    pub height: u16,
}

impl VisibleDimensions {
    pub fn samples_per_picture(self) -> u64 {
        let luma = u64::from(self.width) * u64::from(self.height);
        let chroma = u64::from(self.width.div_ceil(2)) * u64::from(self.height.div_ceil(2));
        luma + 2 * chroma
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecoderEvidence {
    pub output_sha256: Sha256Digest,
    pub picture_count: u64,
    pub visible_dimensions: VisibleDimensions,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OracleEvidence {
    pub output_sha256: Sha256Digest,
    pub metrics_path: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ComparisonMode {
    ParserOnly,
    Exact,
    OraclePixelMetrics,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Manifest {
    path: PathBuf,
    schema_version: SchemaVersion,
    stream_path: PathBuf,
    stream_encoding: StreamEncoding,
    stream_sha256: Sha256Digest,
    coded_picture_order: Vec<PictureIdentity>,
    output_picture_order: Vec<PictureIdentity>,
    expected_video_events: Option<Vec<ExpectedVideoEvent>>,
    expected_error: ExpectedDecodeError,
    expected_picture_sha256: Vec<Sha256Digest>,
    expected_final_picture_sha256: Option<Sha256Digest>,
    decoder: Option<DecoderEvidence>,
    oracle: Option<OracleEvidence>,
}

impl Manifest {
    #[allow(
        clippy::too_many_lines,
        reason = "schema parsing keeps its cross-field validation in one auditable pass"
    )]
    fn parse(root: &Path, path: &Path, text: &str) -> Self {
        let fields = parse_fields(path, text);
        for field in COMMON_FIELDS {
            required(path, &fields, field);
        }
        for field in fields.keys() {
            assert!(
                ALLOWED_FIELDS.contains(&field.as_str()),
                "{} contains unknown field {field}",
                path.display()
            );
        }

        let schema_version = match required(path, &fields, "schema_version") {
            "3" => SchemaVersion::V3,
            version => panic!(
                "{} has unsupported schema_version {version}",
                path.display()
            ),
        };
        let stream_digest_field = "stream_sha256";
        let stream_sha256 = Sha256Digest::parse(
            path,
            stream_digest_field,
            required(path, &fields, stream_digest_field),
        );
        let stream_relative = required(path, &fields, "stream_path");
        let stream_path = checked_repository_path(root, path, stream_relative);
        let stream_encoding = match required(path, &fields, "stream_encoding") {
            "lowercase hexadecimal bytes with ASCII whitespace ignored" => StreamEncoding::Hex,
            "binary MPEG-2 video elementary stream" => StreamEncoding::Binary,
            encoding => panic!(
                "{} has unsupported stream_encoding {encoding}",
                path.display()
            ),
        };
        match (
            stream_path.extension().and_then(|value| value.to_str()),
            stream_encoding,
        ) {
            (Some("hex"), StreamEncoding::Hex) | (Some("m2v"), StreamEncoding::Binary) => {}
            _ => panic!("{} has inconsistent stream_encoding", path.display()),
        }

        let coded_picture_order = parse_picture_order(
            path,
            "coded_picture_order",
            required(path, &fields, "coded_picture_order"),
        );
        let output_picture_order = parse_picture_order(
            path,
            "output_picture_order",
            required(path, &fields, "output_picture_order"),
        );
        let picture_count = parse_u64(
            path,
            "picture_count",
            required(path, &fields, "picture_count"),
        );
        assert_eq!(
            output_picture_order.len(),
            usize::try_from(picture_count).expect("picture count fits usize"),
            "{} output_picture_order count differs from picture_count",
            path.display()
        );
        let expected_video_events =
            parse_expected_video_events(path, required(path, &fields, "expected_video_events"));
        if let Some(expected_video_events) = expected_video_events.as_ref() {
            let expected_event_pictures = expected_video_events
                .iter()
                .filter_map(|event| match event {
                    ExpectedVideoEvent::Picture(identity) => Some(identity.clone()),
                    ExpectedVideoEvent::FormatChanged | ExpectedVideoEvent::EndOfSequence => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                expected_event_pictures,
                output_picture_order,
                "{} picture events differ from output_picture_order",
                path.display()
            );
        }
        let expected_error = parse_error_evidence(
            path,
            required(path, &fields, "expected_error"),
            required(path, &fields, "expected_error_position"),
        );
        let sample_evidence_order = required(path, &fields, "sample_evidence_order");
        assert!(
            matches!(sample_evidence_order, "presentation" | "not-applicable"),
            "{} has invalid sample_evidence_order",
            path.display()
        );

        let expected_picture_sha256 =
            fields
                .get("expected_picture_sha256")
                .map_or_else(Vec::new, |digests| {
                    digests
                        .split(',')
                        .map(|digest| Sha256Digest::parse(path, "expected_picture_sha256", digest))
                        .collect()
                });
        let final_digest_field = "expected_final_picture_sha256";
        let expected_final_picture_sha256 = fields
            .get(final_digest_field)
            .map(|digest| Sha256Digest::parse(path, final_digest_field, digest));

        let comparison_mode = match required(path, &fields, "comparison_mode") {
            "parser-only" => {
                validate_referenced_file(root, path, &fields, "expected_trace");
                assert!(
                    expected_video_events.is_none(),
                    "{} parser-only record has decoder video events",
                    path.display()
                );
                assert_eq!(expected_error.kind, ExpectedDecodeErrorKind::NotApplicable);
                assert_eq!(sample_evidence_order, "not-applicable");
                assert_eq!(picture_count, 0);
                ComparisonMode::ParserOnly
            }
            "exact" => {
                required(path, &fields, "expected_result");
                assert!(
                    expected_video_events.is_some(),
                    "{} exact record lacks decoder video events",
                    path.display()
                );
                if expected_final_picture_sha256.is_some() || !expected_picture_sha256.is_empty() {
                    required(path, &fields, "hash_oracle");
                    required(path, &fields, "hash_oracle_command");
                }
                ComparisonMode::Exact
            }
            "oracle-pixel-metrics" => ComparisonMode::OraclePixelMetrics,
            mode => panic!("{} has unsupported comparison_mode {mode}", path.display()),
        };

        let has_decoder_evidence = fields.contains_key("decoder_output_sha256")
            || fields.contains_key("visible_dimensions");
        let decoder = if has_decoder_evidence {
            let visible_dimensions =
                parse_visible_dimensions(path, required(path, &fields, "visible_dimensions"));
            Some(DecoderEvidence {
                output_sha256: Sha256Digest::parse(
                    path,
                    "decoder_output_sha256",
                    required(path, &fields, "decoder_output_sha256"),
                ),
                picture_count,
                visible_dimensions,
            })
        } else {
            None
        };

        let oracle_fields = [
            "oracle_name",
            "oracle_version",
            "oracle_binary_digest",
            "oracle_command",
            "oracle_output_sha256",
            "oracle_output_layout",
            "oracle_metrics",
        ];
        let has_oracle_evidence = oracle_fields
            .iter()
            .any(|field| fields.contains_key(*field));
        let oracle = if has_oracle_evidence {
            for field in oracle_fields {
                required(path, &fields, field);
            }
            Sha256Digest::parse(
                path,
                "oracle_binary_digest",
                required(path, &fields, "oracle_binary_digest"),
            );
            Some(OracleEvidence {
                output_sha256: Sha256Digest::parse(
                    path,
                    "oracle_output_sha256",
                    required(path, &fields, "oracle_output_sha256"),
                ),
                metrics_path: checked_repository_path(
                    root,
                    path,
                    required(path, &fields, "oracle_metrics"),
                ),
            })
        } else {
            None
        };

        if comparison_mode == ComparisonMode::OraclePixelMetrics {
            assert_eq!(sample_evidence_order, "presentation");
            assert_eq!(expected_error.kind, ExpectedDecodeErrorKind::None);
            assert!(
                expected_video_events.is_some(),
                "{} oracle record lacks decoder video events",
                path.display()
            );
            assert!(
                decoder.is_some(),
                "{} lacks decoder evidence required by oracle-pixel-metrics",
                path.display()
            );
            assert!(
                oracle.is_some(),
                "{} lacks oracle evidence required by oracle-pixel-metrics",
                path.display()
            );
            required(path, &fields, "comparison_details");
            validate_oracle_metrics(
                path,
                &oracle
                    .as_ref()
                    .expect("oracle evidence checked")
                    .metrics_path,
                decoder.as_ref().expect("decoder evidence checked"),
            );
        }

        if comparison_mode != ComparisonMode::ParserOnly {
            if expected_error.kind == ExpectedDecodeErrorKind::None {
                assert_eq!(sample_evidence_order, "presentation");
                assert!(
                    output_picture_order
                        .iter()
                        .all(|identity| identity.field.is_none()),
                    "{} output_picture_order must identify complete frames, not fields",
                    path.display()
                );
                assert_eq!(
                    picture_identity_multiset(&coded_frame_order(path, &coded_picture_order)),
                    picture_identity_multiset(&output_picture_order),
                    "{} successful coded pictures and output frames differ",
                    path.display()
                );
            } else {
                assert_eq!(sample_evidence_order, "not-applicable");
                assert_ne!(expected_error.kind, ExpectedDecodeErrorKind::NotApplicable);
            }
        }

        if !expected_picture_sha256.is_empty() {
            assert_eq!(
                expected_picture_sha256.len(),
                usize::try_from(picture_count).expect("picture count fits usize"),
                "{} expected_picture_sha256 count differs from picture_count",
                path.display()
            );
        }
        if expected_final_picture_sha256.is_some() {
            assert_ne!(
                picture_count,
                0,
                "{} has a final picture digest with zero pictures",
                path.display()
            );
        }
        if let (Some(last), Some(final_picture)) = (
            expected_picture_sha256.last(),
            expected_final_picture_sha256.as_ref(),
        ) {
            assert_eq!(
                last,
                final_picture,
                "{} final expected picture digest differs from the ordered list",
                path.display()
            );
        }

        let manifest = Self {
            path: path.to_owned(),
            schema_version,
            stream_path,
            stream_encoding,
            stream_sha256,
            coded_picture_order,
            output_picture_order,
            expected_video_events,
            expected_error,
            expected_picture_sha256,
            expected_final_picture_sha256,
            decoder,
            oracle,
        };
        assert_eq!(
            Sha256Digest::of(&manifest.read_stream()),
            manifest.stream_sha256,
            "{} has a stale encoded stream digest",
            path.display()
        );
        manifest
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> SchemaVersion {
        self.schema_version
    }

    pub fn stream_path(&self) -> &Path {
        &self.stream_path
    }

    pub fn coded_picture_order(&self) -> &[PictureIdentity] {
        &self.coded_picture_order
    }

    pub fn output_picture_order(&self) -> &[PictureIdentity] {
        &self.output_picture_order
    }

    pub fn expected_video_events(&self) -> Option<&[ExpectedVideoEvent]> {
        self.expected_video_events.as_deref()
    }

    pub fn expected_error(&self) -> ExpectedDecodeError {
        self.expected_error
    }

    pub fn read_stream(&self) -> Vec<u8> {
        match self.stream_encoding {
            StreamEncoding::Hex => {
                let text = fs::read_to_string(&self.stream_path).unwrap_or_else(|error| {
                    panic!("read fixture {}: {error}", self.stream_path.display())
                });
                text.split_ascii_whitespace()
                    .map(|value| {
                        assert_eq!(
                            value.len(),
                            2,
                            "{} has a non-byte token",
                            self.stream_path.display()
                        );
                        assert!(
                            value.bytes().all(|byte| byte.is_ascii_hexdigit())
                                && value.bytes().all(|byte| !byte.is_ascii_uppercase()),
                            "{} is not lowercase hexadecimal",
                            self.stream_path.display()
                        );
                        u8::from_str_radix(value, 16).expect("validated hexadecimal byte")
                    })
                    .collect()
            }
            StreamEncoding::Binary => fs::read(&self.stream_path).unwrap_or_else(|error| {
                panic!("read fixture {}: {error}", self.stream_path.display())
            }),
        }
    }

    pub fn expected_picture_sha256(&self) -> &[Sha256Digest] {
        &self.expected_picture_sha256
    }

    pub fn expected_final_picture_sha256(&self) -> Option<&Sha256Digest> {
        self.expected_final_picture_sha256.as_ref()
    }

    pub fn decoder_evidence(&self) -> Option<&DecoderEvidence> {
        self.decoder.as_ref()
    }

    pub fn oracle_evidence(&self) -> Option<&OracleEvidence> {
        self.oracle.as_ref()
    }
}

#[derive(Debug)]
pub struct ManifestCatalog {
    root: PathBuf,
    manifests: Vec<Manifest>,
}

impl ManifestCatalog {
    pub fn load() -> Self {
        let root = repository_root();
        let manifest_directory = root.join("testdata/manifests");
        let mut manifest_paths = read_directory_files(&manifest_directory, "txt");
        manifest_paths.sort();
        let manifests = manifest_paths
            .into_iter()
            .map(|path| {
                let text = fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("read manifest {}: {error}", path.display()));
                Manifest::parse(&root, &path, &text)
            })
            .collect();
        Self { root, manifests }
    }

    pub fn manifests(&self) -> &[Manifest] {
        &self.manifests
    }

    pub fn assert_complete_fixture_coverage(&self) {
        let fixtures = discover_fixtures(&self.root);
        let mut described = BTreeSet::new();
        for manifest in &self.manifests {
            let stream_path = repository_relative(&self.root, manifest.stream_path());
            assert!(
                described.insert(stream_path.clone()),
                "multiple manifests describe {stream_path}"
            );
        }
        assert_eq!(
            described, fixtures,
            "tracked generated streams and manifest stream_path values differ"
        );
    }

    pub fn parse_text_for_test(&self, path: &Path, text: &str) -> Manifest {
        Manifest::parse(&self.root, path, text)
    }
}

fn parse_fields(path: &Path, text: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{}:{} is not a key=value field", path.display(), index + 1));
        assert!(
            !key.is_empty() && !value.is_empty(),
            "{}:{} has an empty key or value",
            path.display(),
            index + 1
        );
        assert!(
            fields.insert(key.to_owned(), value.to_owned()).is_none(),
            "{}:{} duplicates field {key}",
            path.display(),
            index + 1
        );
    }
    fields
}

fn required<'a>(path: &Path, fields: &'a BTreeMap<String, String>, field: &str) -> &'a str {
    fields
        .get(field)
        .unwrap_or_else(|| panic!("{} is missing field {field}", path.display()))
}

fn parse_u64(path: &Path, field: &str, value: &str) -> u64 {
    value
        .parse::<u64>()
        .unwrap_or_else(|error| panic!("{} has invalid {field}: {error}", path.display()))
}

fn parse_picture_order(path: &Path, field: &str, value: &str) -> Vec<PictureIdentity> {
    if value == "none" {
        return Vec::new();
    }
    value
        .split(',')
        .map(|identity| parse_picture_identity(path, field, identity))
        .collect()
}

fn parse_picture_identity(path: &Path, field: &str, value: &str) -> PictureIdentity {
    let mut parts = value.split(':');
    let group = parts
        .next()
        .and_then(|value| value.strip_prefix('g'))
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or_else(|| panic!("{} has invalid {field} identity {value}", path.display()));
    let coding_type = match parts.next() {
        Some("I") => 'I',
        Some("P") => 'P',
        Some("B") => 'B',
        _ => panic!("{} has invalid {field} identity {value}", path.display()),
    };
    let temporal_reference = parts
        .next()
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| *value <= 1023)
        .unwrap_or_else(|| panic!("{} has invalid {field} identity {value}", path.display()));
    let field_parity = match parts.next() {
        None => None,
        Some("T") => Some('T'),
        Some("B") => Some('B'),
        _ => panic!("{} has invalid {field} identity {value}", path.display()),
    };
    assert!(
        parts.next().is_none(),
        "{} has invalid {field} identity {value}",
        path.display()
    );
    PictureIdentity {
        group,
        coding_type,
        temporal_reference,
        field: field_parity,
    }
}

fn parse_expected_video_events(path: &Path, value: &str) -> Option<Vec<ExpectedVideoEvent>> {
    if value == "not-applicable" {
        return None;
    }
    let mut events = Vec::new();
    let mut saw_format = false;
    let mut format_active = false;
    for event in value.split(',') {
        match event {
            "format" => {
                saw_format = true;
                format_active = true;
                events.push(ExpectedVideoEvent::FormatChanged);
            }
            "end" => {
                assert!(
                    format_active,
                    "{} places an end event before a format",
                    path.display()
                );
                format_active = false;
                events.push(ExpectedVideoEvent::EndOfSequence);
            }
            _ => {
                let identity = event.strip_prefix("picture:").unwrap_or_else(|| {
                    panic!(
                        "{} has invalid expected_video_events token {event}",
                        path.display()
                    )
                });
                assert!(
                    format_active,
                    "{} places a picture event before a format or after end",
                    path.display()
                );
                events.push(ExpectedVideoEvent::Picture(parse_picture_identity(
                    path,
                    "expected_video_events",
                    identity,
                )));
            }
        }
    }
    assert!(
        saw_format,
        "{} lacks an expected format event",
        path.display()
    );
    Some(events)
}

fn parse_error_evidence(path: &Path, error: &str, position: &str) -> ExpectedDecodeError {
    let kind = match error {
        "none" => ExpectedDecodeErrorKind::None,
        "not-applicable" => ExpectedDecodeErrorKind::NotApplicable,
        "stream.malformed.picture-data.missing-macroblocks" => {
            ExpectedDecodeErrorKind::StreamMissingMacroblocks
        }
        "stream.malformed.picture-data.overlapping-slice" => {
            ExpectedDecodeErrorKind::StreamOverlappingSlice
        }
        "intra-slice.syntax.malformed.macroblock.nonzero-padding" => {
            ExpectedDecodeErrorKind::IntraSliceNonZeroPadding
        }
        "intra-slice.syntax.incomplete.block" => ExpectedDecodeErrorKind::IntraSliceIncompleteBlock,
        _ => panic!("{} has unsupported expected_error {error}", path.display()),
    };
    let position = match kind {
        ExpectedDecodeErrorKind::None => {
            assert_eq!(position, "none");
            None
        }
        ExpectedDecodeErrorKind::NotApplicable => {
            assert_eq!(position, "not-applicable");
            None
        }
        _ => {
            let (byte, bit) = position.split_once(':').unwrap_or_else(|| {
                panic!("{} has invalid expected_error_position", path.display())
            });
            let byte_offset = parse_u64(path, "expected_error_position byte", byte);
            let bit_offset = bit.parse::<u8>().unwrap_or_else(|error| {
                panic!(
                    "{} has invalid expected_error_position bit: {error}",
                    path.display()
                )
            });
            assert!(
                bit_offset < 8,
                "{} has invalid expected_error_position bit",
                path.display()
            );
            Some(StreamPosition {
                byte_offset,
                bit_offset,
            })
        }
    };
    ExpectedDecodeError { kind, position }
}

fn picture_identity_multiset(order: &[PictureIdentity]) -> BTreeMap<PictureIdentity, usize> {
    let mut counts = BTreeMap::new();
    for identity in order {
        *counts.entry(identity.clone()).or_default() += 1;
    }
    counts
}

fn coded_frame_order(path: &Path, coded: &[PictureIdentity]) -> Vec<PictureIdentity> {
    let mut frames = Vec::new();
    let mut index = 0;
    while index < coded.len() {
        let first = &coded[index];
        let Some(first_field) = first.field else {
            frames.push(first.clone());
            index += 1;
            continue;
        };
        let second = coded.get(index + 1).unwrap_or_else(|| {
            panic!(
                "{} ends coded_picture_order after one field",
                path.display()
            )
        });
        let second_field = second.field.unwrap_or_else(|| {
            panic!(
                "{} pairs a coded field with a frame picture",
                path.display()
            )
        });
        assert_ne!(
            first_field,
            second_field,
            "{} field pair repeats parity",
            path.display()
        );
        assert_eq!(
            first.group,
            second.group,
            "{} field pair crosses GOP identities",
            path.display()
        );
        let coding_type = match (first.coding_type, second.coding_type) {
            ('I', 'I' | 'P') => 'I',
            ('P', 'P') => 'P',
            ('B', 'B') => 'B',
            _ => panic!("{} has illegal coded field type pair", path.display()),
        };
        frames.push(PictureIdentity {
            group: first.group,
            coding_type,
            temporal_reference: first.temporal_reference,
            field: None,
        });
        index += 2;
    }
    frames
}

fn parse_visible_dimensions(path: &Path, value: &str) -> VisibleDimensions {
    let (width, height) = value
        .split_once('x')
        .unwrap_or_else(|| panic!("{} has invalid visible_dimensions", path.display()));
    let width = width
        .parse::<u16>()
        .unwrap_or_else(|error| panic!("{} has invalid visible width: {error}", path.display()));
    let height = height
        .parse::<u16>()
        .unwrap_or_else(|error| panic!("{} has invalid visible height: {error}", path.display()));
    assert!(
        width != 0 && height != 0,
        "{} has zero visible dimensions",
        path.display()
    );
    VisibleDimensions { width, height }
}

fn validate_oracle_metrics(manifest: &Path, metrics_path: &Path, decoder: &DecoderEvidence) {
    let text = fs::read_to_string(metrics_path)
        .unwrap_or_else(|error| panic!("read metrics {}: {error}", metrics_path.display()));
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(
        lines.len(),
        5,
        "{} referenced metrics must contain one count and four plane rows",
        manifest.display()
    );
    let picture_count = lines[0]
        .strip_prefix("frames=")
        .unwrap_or_else(|| panic!("{} metrics lacks frames count", manifest.display()))
        .parse::<u64>()
        .unwrap_or_else(|error| {
            panic!("{} metrics has invalid frames: {error}", manifest.display())
        });
    assert_eq!(
        picture_count,
        decoder.picture_count,
        "{} metrics frame count differs from picture_count",
        manifest.display()
    );

    let dimensions = decoder.visible_dimensions;
    let luma = u64::from(dimensions.width) * u64::from(dimensions.height) * picture_count;
    let chroma = u64::from(dimensions.width.div_ceil(2))
        * u64::from(dimensions.height.div_ceil(2))
        * picture_count;
    for (line, plane, expected_samples) in [
        (lines[1], "Y", luma),
        (lines[2], "Cb", chroma),
        (lines[3], "Cr", chroma),
        (lines[4], "all", luma + 2 * chroma),
    ] {
        validate_metric_row(manifest, line, plane, expected_samples);
    }
}

fn validate_metric_row(manifest: &Path, line: &str, plane: &str, expected_samples: u64) {
    let fields = line
        .split_ascii_whitespace()
        .map(|field| {
            field
                .split_once('=')
                .unwrap_or_else(|| panic!("{} has malformed metric {field}", manifest.display()))
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        fields.len(),
        8,
        "{} metrics row for {plane} has duplicate or missing fields",
        manifest.display()
    );
    assert_eq!(
        required_metric(manifest, &fields, "plane"),
        plane,
        "{} metrics planes are out of order",
        manifest.display()
    );
    let samples = parse_metric_u64(manifest, &fields, "samples");
    let differing = parse_metric_u64(manifest, &fields, "differing");
    let max_abs = parse_metric_u64(manifest, &fields, "max_abs");
    assert_eq!(
        samples,
        expected_samples,
        "{} {plane} sample count differs from the manifest",
        manifest.display()
    );
    assert!(
        differing <= samples,
        "{} {plane} differing samples exceed samples",
        manifest.display()
    );
    assert!(
        u8::try_from(max_abs).is_ok(),
        "{} {plane} max_abs exceeds one sample",
        manifest.display()
    );
    for field in ["differing_percent", "mae", "rmse", "psnr_db"] {
        let value = required_metric(manifest, &fields, field)
            .parse::<f64>()
            .unwrap_or_else(|error| {
                panic!(
                    "{} has invalid {plane} {field}: {error}",
                    manifest.display()
                )
            });
        assert!(
            !value.is_nan() && value >= 0.0,
            "{} has invalid {plane} {field}",
            manifest.display()
        );
    }
}

fn required_metric<'a>(manifest: &Path, fields: &'a BTreeMap<&str, &str>, field: &str) -> &'a str {
    fields
        .get(field)
        .copied()
        .unwrap_or_else(|| panic!("{} metrics row lacks {field}", manifest.display()))
}

fn parse_metric_u64(manifest: &Path, fields: &BTreeMap<&str, &str>, field: &str) -> u64 {
    required_metric(manifest, fields, field)
        .parse::<u64>()
        .unwrap_or_else(|error| {
            panic!("{} has invalid metric {field}: {error}", manifest.display())
        })
}

fn validate_referenced_file(
    root: &Path,
    manifest: &Path,
    fields: &BTreeMap<String, String>,
    field: &str,
) {
    checked_repository_path(root, manifest, required(manifest, fields, field));
}

fn checked_repository_path(root: &Path, manifest: &Path, relative: &str) -> PathBuf {
    let relative_path = Path::new(relative);
    assert!(
        relative_path
            .components()
            .all(|component| matches!(component, Component::Normal(_))),
        "{} contains non-repository path {relative}",
        manifest.display()
    );
    let path = root.join(relative_path);
    assert!(
        path.is_file(),
        "{} references missing file {relative}",
        manifest.display()
    );
    path
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root is available")
}

fn discover_fixtures(root: &Path) -> BTreeSet<String> {
    [
        root.join("testdata/generated/streams"),
        root.join("testdata/generated/malformed"),
    ]
    .into_iter()
    .flat_map(|directory| {
        let mut files = read_directory_files(&directory, "hex");
        files.extend(read_directory_files(&directory, "m2v"));
        files
    })
    .map(|path| repository_relative(root, &path))
    .collect()
}

fn read_directory_files(directory: &Path, extension: &str) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("directory entry is readable").path())
        .filter(|path| path.extension().is_some_and(|value| value == extension))
        .collect()
}

fn repository_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("fixture is below repository root")
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}
