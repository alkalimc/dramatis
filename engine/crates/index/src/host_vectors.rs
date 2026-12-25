use super::check_vectors;

#[test]
fn shared_vectors_match_the_forge() {
    check_vectors(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../forge/tests/fixtures/segment_vectors.json"),
    );
    // The private repo keeps vectors with non-ASCII text; point at them to check this
    // side against the same expectations.
    if let Some(extra) = std::env::var_os("DRAMATIS_EXTRA_SEGMENT_VECTORS") {
        check_vectors(std::path::Path::new(&extra));
    }
}
