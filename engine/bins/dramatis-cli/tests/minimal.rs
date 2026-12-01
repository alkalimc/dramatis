//! The terminal client against a corpus of only the required parts (units and their lexical
//! index): `inspect`, `search` and a plain chat run with no endpoints, so no model and no
//! keychain are involved.

use std::io::Write;
use std::process::{Command, Stdio};

use folio::fixture::{Builder, TempFolio, UnitSpec};

fn bare() -> TempFolio {
    let mut b = Builder::minimal();
    for (id, page, text) in [
        ("m1", "Harbour", "The lantern burns at the harbour"),
        ("m2", "Cape", "Boats return before the tide"),
    ] {
        b.unit(UnitSpec {
            id,
            template: "note",
            page,
            text,
            ..UnitSpec::default()
        });
    }
    b.finish()
}

fn cli(folio: &TempFolio) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dramatis-cli"));
    c.arg("--folio").arg(folio.path());
    // Never the user's own home.
    c.env(
        "DRAMATIS_HOME",
        std::env::temp_dir().join("dramatis-cli-minimal"),
    );
    c
}

#[test]
fn inspect_and_search_read_a_bare_corpus() {
    let file = bare();
    let out = cli(&file).arg("inspect").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("units      2") && text.contains("(unnamed)"),
        "{text}"
    );
    assert!(text.contains("note"), "{text}");

    let out = cli(&file).args(["search", "lantern"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("Harbour"), "{text}");
}

#[test]
fn a_plain_chat_run_lists_nobody_and_searches() {
    let file = bare();
    let mut child = cli(&file)
        .args(["chat", "--plain", "--fresh"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/list\n/search lantern\n/quit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(text.contains("Harbour"), "{text}");
}
