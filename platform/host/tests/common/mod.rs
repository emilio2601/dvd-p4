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
    "comparison_mode",
    "redistribution_classification",
];

const ALLOWED_FIELDS: &[&str] = &[
    "schema_version",
    "stream_path",
    "stream_encoding",
    "stream_sha256",
    "decoded_stream_sha256",
    "source_kind",
    "generator_name",
    "generator_version",
    "generator_binary_digest",
    "generator_arguments",
    "input_digest",
    "output_layout",
    "supported_subset_expectation",
    "comparison_mode",
    "comparison_details",
    "redistribution_classification",
    "expected_trace",
    "expected_result",
    "expected_picture_sha256",
    "expected_final_picture_sha256",
    "expected_frame_sha256",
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
    "frame_count",
    "visible_dimensions",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaVersion {
    V1,
    V2,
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
            "1" => SchemaVersion::V1,
            "2" => SchemaVersion::V2,
            version => panic!(
                "{} has unsupported schema_version {version}",
                path.display()
            ),
        };
        let stream_digest_field = versioned_field(
            path,
            &fields,
            schema_version,
            "decoded_stream_sha256",
            "stream_sha256",
        );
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

        let expected_picture_sha256 =
            fields
                .get("expected_picture_sha256")
                .map_or_else(Vec::new, |digests| {
                    assert_eq!(
                        schema_version,
                        SchemaVersion::V2,
                        "{} uses expected_picture_sha256 before schema version 2",
                        path.display()
                    );
                    digests
                        .split(',')
                        .map(|digest| Sha256Digest::parse(path, "expected_picture_sha256", digest))
                        .collect()
                });
        let final_digest_field = versioned_field(
            path,
            &fields,
            schema_version,
            "expected_frame_sha256",
            "expected_final_picture_sha256",
        );
        let expected_final_picture_sha256 = fields
            .get(final_digest_field)
            .map(|digest| Sha256Digest::parse(path, final_digest_field, digest));

        let comparison_mode = match required(path, &fields, "comparison_mode") {
            "parser-only" => {
                validate_referenced_file(root, path, &fields, "expected_trace");
                ComparisonMode::ParserOnly
            }
            "exact" => {
                required(path, &fields, "expected_result");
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
            || fields.contains_key("picture_count")
            || fields.contains_key("frame_count")
            || fields.contains_key("visible_dimensions");
        let decoder = if has_decoder_evidence {
            let picture_count_field = versioned_field(
                path,
                &fields,
                schema_version,
                "frame_count",
                "picture_count",
            );
            let picture_count = parse_nonzero_u64(
                path,
                picture_count_field,
                required(path, &fields, picture_count_field),
            );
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

        if let Some(decoder) = &decoder
            && !expected_picture_sha256.is_empty()
        {
            assert_eq!(
                expected_picture_sha256.len(),
                usize::try_from(decoder.picture_count).expect("picture count fits usize"),
                "{} expected_picture_sha256 count differs from picture_count",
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

    pub fn parse_text_for_compatibility_test(&self, path: &Path, text: &str) -> Manifest {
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

fn versioned_field<'a>(
    path: &Path,
    fields: &BTreeMap<String, String>,
    version: SchemaVersion,
    v1: &'a str,
    v2: &'a str,
) -> &'a str {
    let (required_field, forbidden_field) = match version {
        SchemaVersion::V1 => (v1, v2),
        SchemaVersion::V2 => (v2, v1),
    };
    assert!(
        !fields.contains_key(forbidden_field),
        "{} uses {forbidden_field} with the wrong schema version",
        path.display()
    );
    required_field
}

fn required<'a>(path: &Path, fields: &'a BTreeMap<String, String>, field: &str) -> &'a str {
    fields
        .get(field)
        .unwrap_or_else(|| panic!("{} is missing field {field}", path.display()))
}

fn parse_nonzero_u64(path: &Path, field: &str, value: &str) -> u64 {
    let parsed = value
        .parse::<u64>()
        .unwrap_or_else(|error| panic!("{} has invalid {field}: {error}", path.display()));
    assert_ne!(parsed, 0, "{} has zero {field}", path.display());
    parsed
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
