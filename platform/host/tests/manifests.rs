use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};

const COMMON_FIELDS: &[&str] = &[
    "schema_version",
    "stream_path",
    "stream_encoding",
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
    "redistribution_classification",
];

const ALLOWED_FIELDS: &[&str] = &[
    "schema_version",
    "stream_path",
    "stream_encoding",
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
    "frame_count",
    "visible_dimensions",
];

#[test]
fn every_generated_stream_has_one_valid_manifest() {
    let root = repository_root();
    let fixtures = discover_fixtures(&root);
    let manifest_directory = root.join("testdata/manifests");
    let mut manifest_paths = read_directory_files(&manifest_directory, "txt");
    manifest_paths.sort();

    let mut described = BTreeSet::new();
    for manifest_path in manifest_paths {
        let manifest = parse_manifest(&manifest_path);
        validate_manifest(&root, &manifest_path, &manifest);
        let stream_path = required(&manifest_path, &manifest, "stream_path");
        assert!(
            described.insert(stream_path.to_owned()),
            "multiple manifests describe {stream_path}"
        );
    }

    assert_eq!(
        described, fixtures,
        "tracked generated streams and manifest stream_path values differ"
    );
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

fn parse_manifest(path: &Path) -> BTreeMap<String, String> {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read manifest {}: {error}", path.display()));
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

fn validate_manifest(root: &Path, path: &Path, fields: &BTreeMap<String, String>) {
    for field in COMMON_FIELDS {
        required(path, fields, field);
    }
    for field in fields.keys() {
        assert!(
            ALLOWED_FIELDS.contains(&field.as_str()),
            "{} contains unknown field {field}",
            path.display()
        );
    }
    assert_eq!(required(path, fields, "schema_version"), "1");

    let stream_relative = required(path, fields, "stream_path");
    let stream_path = checked_repository_path(root, path, stream_relative);
    let stream_bytes = read_stream(&stream_path, required(path, fields, "stream_encoding"));
    assert_eq!(
        required(path, fields, "decoded_stream_sha256"),
        sha256_hex(&stream_bytes),
        "{} has a stale decoded stream digest",
        path.display()
    );

    match required(path, fields, "comparison_mode") {
        "parser-only" => validate_referenced_file(root, path, fields, "expected_trace"),
        "exact" => {
            required(path, fields, "expected_result");
            if let Some(hash) = fields.get("expected_frame_sha256") {
                validate_sha256(path, "expected_frame_sha256", hash);
                required(path, fields, "hash_oracle");
                required(path, fields, "hash_oracle_command");
            }
        }
        "oracle-pixel-metrics" => {
            for field in [
                "oracle_name",
                "oracle_version",
                "oracle_binary_digest",
                "oracle_command",
                "oracle_output_sha256",
                "oracle_output_layout",
                "decoder_output_sha256",
                "frame_count",
                "visible_dimensions",
            ] {
                required(path, fields, field);
            }
            validate_sha256(
                path,
                "oracle_binary_digest",
                required(path, fields, "oracle_binary_digest"),
            );
            validate_sha256(
                path,
                "oracle_output_sha256",
                required(path, fields, "oracle_output_sha256"),
            );
            validate_sha256(
                path,
                "decoder_output_sha256",
                required(path, fields, "decoder_output_sha256"),
            );
            validate_referenced_file(root, path, fields, "oracle_metrics");
        }
        mode => panic!("{} has unsupported comparison_mode {mode}", path.display()),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            write!(output, "{byte:02x}").expect("writing to a string cannot fail");
            output
        })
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

fn validate_referenced_file(
    root: &Path,
    manifest: &Path,
    fields: &BTreeMap<String, String>,
    field: &str,
) {
    checked_repository_path(root, manifest, required(manifest, fields, field));
}

fn read_stream(path: &Path, encoding: &str) -> Vec<u8> {
    match (path.extension().and_then(|value| value.to_str()), encoding) {
        (Some("hex"), "lowercase hexadecimal bytes with ASCII whitespace ignored") => {
            let text = fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read fixture {}: {error}", path.display()));
            text.split_ascii_whitespace()
                .map(|value| {
                    assert_eq!(value.len(), 2, "{} has a non-byte token", path.display());
                    assert!(
                        value.bytes().all(|byte| byte.is_ascii_hexdigit())
                            && value.bytes().all(|byte| !byte.is_ascii_uppercase()),
                        "{} is not lowercase hexadecimal",
                        path.display()
                    );
                    u8::from_str_radix(value, 16).expect("validated hexadecimal byte")
                })
                .collect()
        }
        (Some("m2v"), "binary MPEG-2 video elementary stream") => fs::read(path)
            .unwrap_or_else(|error| panic!("read fixture {}: {error}", path.display())),
        _ => panic!("{} has inconsistent stream_encoding", path.display()),
    }
}

fn required<'a>(path: &Path, fields: &'a BTreeMap<String, String>, field: &str) -> &'a str {
    fields
        .get(field)
        .unwrap_or_else(|| panic!("{} is missing field {field}", path.display()))
}

fn validate_sha256(path: &Path, field: &str, value: &str) {
    assert!(
        value.len() == 64
            && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            && value.bytes().all(|byte| !byte.is_ascii_uppercase()),
        "{} has invalid {field}",
        path.display()
    );
}
