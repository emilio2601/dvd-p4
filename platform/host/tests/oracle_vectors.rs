mod common;

use dvd_p4_host::{decode_m2v_bytes, write_visible_frame};

use common::{ManifestCatalog, Sha256Digest};

#[test]
fn manifest_decoder_vectors_are_chunk_invariant() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        let Some(expected) = manifest.decoder_evidence() else {
            continue;
        };
        let bytes = manifest.read_stream();
        let samples_per_picture = expected.visible_dimensions.samples_per_picture();
        let expected_visible_samples = samples_per_picture * expected.picture_count;

        for chunk_bytes in [1, 4_096, bytes.len()] {
            let mut output = Vec::with_capacity(
                usize::try_from(expected_visible_samples).expect("fixture output fits usize"),
            );
            let mut observed_dimensions = None;
            let report = decode_m2v_bytes(&bytes, chunk_bytes, |picture| {
                let dimensions = (picture.layout.visible_width, picture.layout.visible_height);
                if let Some(previous) = observed_dimensions {
                    assert_eq!(dimensions, previous);
                } else {
                    observed_dimensions = Some(dimensions);
                }
                write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
            })
            .unwrap_or_else(|error| panic!("decode {}: {error}", manifest.path().display()));

            assert_eq!(report.pictures, expected.picture_count);
            assert_eq!(report.visible_samples, expected_visible_samples);
            assert_eq!(
                observed_dimensions,
                Some((
                    expected.visible_dimensions.width,
                    expected.visible_dimensions.height
                ))
            );
            assert_eq!(Sha256Digest::of(&output), expected.output_sha256);

            let samples_per_picture = usize::try_from(samples_per_picture)
                .expect("fixture picture sample count fits usize");
            let picture_count =
                usize::try_from(expected.picture_count).expect("fixture picture count fits usize");
            assert_eq!(output.len(), samples_per_picture * picture_count);
            for (picture, expected_digest) in output
                .chunks_exact(samples_per_picture)
                .zip(manifest.expected_picture_sha256())
            {
                assert_eq!(Sha256Digest::of(picture), *expected_digest);
            }
            if let Some(expected_digest) = manifest.expected_final_picture_sha256() {
                assert_eq!(
                    Sha256Digest::of(&output[output.len() - samples_per_picture..]),
                    *expected_digest
                );
            }
        }
    }
}
