fn main() {
    let ui = "../../../frontend/ui/package.json";
    println!("cargo:rerun-if-changed={ui}");
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(ui).expect(
        "Missing UI sources. Run git submodule update --init -- frontend at repository root",
    ))
    .expect("Invalid frontend/ui/package.json");
    assert_eq!(
        manifest["version"],
        env!("CARGO_PKG_VERSION"),
        "UI and desktop releases must match"
    );
    tauri_build::build();
    // The app's manifest (common controls 6) goes into the app only; a test binary that
    // links the same code does not start on Windows without it.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("windows-test-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-tests=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
