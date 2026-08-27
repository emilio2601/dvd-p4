mod common;

use std::{fs, panic};

use common::{ManifestCatalog, SchemaVersion};

#[test]
fn every_generated_stream_has_one_valid_typed_manifest() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        assert_eq!(
            manifest.schema_version(),
            SchemaVersion::V3,
            "{} has not migrated to schema version 3",
            manifest.path().display()
        );
    }
    catalog.assert_complete_fixture_coverage();
}

#[test]
fn older_schema_versions_are_rejected() {
    let catalog = ManifestCatalog::load();
    let source = catalog
        .manifests()
        .iter()
        .find(|manifest| manifest.path().ends_with("progressive-p-32x32-motion.txt"))
        .expect("representative schema version 3 manifest is present");
    let text = fs::read_to_string(source.path()).expect("manifest is readable");
    for version in ["1", "2"] {
        let legacy = text.replacen("schema_version=3", &format!("schema_version={version}"), 1);
        assert!(
            panic::catch_unwind(|| catalog.parse_text_for_test(source.path(), &legacy)).is_err(),
            "schema version {version} must be rejected"
        );
    }
}

#[test]
fn schema_rejects_unknown_duplicate_and_missing_fields() {
    let catalog = ManifestCatalog::load();
    let source = catalog
        .manifests()
        .iter()
        .find(|manifest| manifest.path().ends_with("intra-16x16-gray.txt"))
        .expect("representative manifest is present");
    let text = fs::read_to_string(source.path()).expect("manifest is readable");
    let invalid = [
        format!("{text}unknown_field=value\n"),
        format!("{text}schema_version=3\n"),
        text.replacen("coded_picture_order=g0:I:0\n", "", 1),
    ];
    for record in invalid {
        assert!(
            panic::catch_unwind(|| catalog.parse_text_for_test(source.path(), &record)).is_err(),
            "strict field validation must reject the record"
        );
    }
}

#[test]
fn negative_records_allow_zero_emitted_pictures() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests().iter().filter(|manifest| {
        manifest
            .stream_path()
            .to_string_lossy()
            .contains("/malformed/")
    }) {
        assert!(manifest.output_picture_order().is_empty());
        assert!(!manifest.coded_picture_order().is_empty());
        assert!(manifest.decoder_evidence().is_none());
    }
}
