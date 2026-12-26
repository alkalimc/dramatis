//! Contract: `frontend/ui/src/api/gen.ts` is exactly what the `api` types export.
//!
//! Writes the file every run, so `cargo test -p dramatis --test bindings` is also the way
//! to regenerate it. CI runs it and then `git -C frontend diff --exit-code -- ui/src/api/gen.ts`.

use std::path::PathBuf;

#[test]
fn export_bindings() {
    let path = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../../../frontend/ui/src/api/gen.ts");
    api::export_bindings(&path).expect("export TypeScript bindings");
    let first = std::fs::read_to_string(&path).unwrap();
    api::export_bindings(&path).unwrap();
    assert_eq!(
        first,
        std::fs::read_to_string(&path).unwrap(),
        "export is not deterministic"
    );
    // Specta inserts trailing spaces before inline field documentation.
    let lines: Vec<_> = first.lines().map(str::trim_end).collect();
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
}
