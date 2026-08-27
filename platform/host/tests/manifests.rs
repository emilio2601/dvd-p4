mod common;

use std::fs;

use common::{ManifestCatalog, SchemaVersion};

#[test]
fn every_generated_stream_has_one_valid_typed_manifest() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        assert_eq!(
            manifest.schema_version(),
            SchemaVersion::V2,
            "{} has not migrated to schema version 2",
            manifest.path().display()
        );
    }
    catalog.assert_complete_fixture_coverage();
}

#[test]
fn schema_v1_digest_and_picture_aliases_remain_readable() {
    let catalog = ManifestCatalog::load();
    let source = catalog
        .manifests()
        .iter()
        .find(|manifest| manifest.path().ends_with("progressive-p-32x32-motion.txt"))
        .expect("representative schema version 2 manifest is present");
    let text = fs::read_to_string(source.path()).expect("manifest is readable");
    let v1 = text
        .replacen("schema_version=2", "schema_version=1", 1)
        .replacen("stream_sha256=", "decoded_stream_sha256=", 1)
        .replacen(
            "expected_final_picture_sha256=",
            "expected_frame_sha256=",
            1,
        )
        .replacen("picture_count=", "frame_count=", 1);
    let parsed = catalog.parse_text_for_compatibility_test(source.path(), &v1);

    assert_eq!(parsed.schema_version(), SchemaVersion::V1);
    assert_eq!(parsed.stream_path(), source.stream_path());
    assert_eq!(
        parsed.expected_final_picture_sha256(),
        source.expected_final_picture_sha256()
    );
    assert_eq!(parsed.decoder_evidence(), source.decoder_evidence());
    assert_eq!(parsed.oracle_evidence(), source.oracle_evidence());
}
