//! Check the checked-in bindings without changing the UI checkout.

use std::fs;
use std::path::PathBuf;

#[test]
fn export_bindings() {
    let path = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../../../frontend/ui/src/api/gen.ts");
    let dir = tempfile::tempdir().unwrap();
    let export = || {
        let file = dir.path().join("gen.ts");
        dramatis::export_bindings(&file).expect("export TypeScript bindings");
        let text = fs::read_to_string(&file).unwrap();
        fs::remove_file(file).unwrap();
        text
    };
    let first = export();
    assert!(first == export(), "export is not deterministic");
    // Specta inserts trailing spaces before inline field documentation.
    let expected = first
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    if std::env::var("DRAMATIS_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&path, &expected).expect("write TypeScript bindings");
    }
    let actual = fs::read_to_string(&path).expect("read bindings from the frontend checkout");
    if actual != expected {
        let line = actual
            .split_inclusive('\n')
            .zip(expected.split_inclusive('\n'))
            .take_while(|(a, b)| a == b)
            .count()
            + 1;
        panic!(
            "gen.ts differs at line {line}. Review the contract, then run \
             DRAMATIS_UPDATE_BINDINGS=1 cargo test --locked -p dramatis --test bindings"
        );
    }
}
