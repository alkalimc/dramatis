// A CLI-only checkout need not include the compiler. The shared index tests read
// this registration and require the fixture in a full workspace test.
#[test]
fn register_the_pinned_compiler_vectors() {
    assert_eq!(
        include_str!("../../../tests/segment-vectors.path").trim(),
        "../forge/compiler/tests/fixtures/segment_vectors.json"
    );
}
