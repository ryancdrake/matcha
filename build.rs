// Link clang's macOS runtime on apple-darwin targets.
//
// ort-sys rc.14 (pykeio/ort#625) removed the `clang_rt.osx` link that rc.13
// emitted. The prebuilt ONNX Runtime archive's CoreML objects call
// `__isPlatformVersionAtLeast` for their `@available` checks; std defines that
// symbol, but with LTO enabled rustc drops it when only native code references
// it (rust-lang/rust#164915, pykeio/ort#681). Result: aarch64-apple-darwin
// release builds fail to link with "undefined symbol: ___isPlatformVersionAtLeast".
//
// Linking clang's runtime restores the symbol. An archive contributes members
// only for symbols that are still undefined, so this is inert wherever std's
// definition survives — exactly the rc.13 behavior. Only affects macOS targets.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let cc = std::env::var("CC").unwrap_or_else(|_| "clang".to_string());
    let out = std::process::Command::new(cc)
        .arg("--print-search-dirs")
        .output()
        .expect("failed to run `$CC --print-search-dirs` to locate the macOS compiler runtime");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let base = stdout
        .lines()
        .find_map(|l| l.strip_prefix("libraries: ="))
        .expect("`$CC --print-search-dirs` produced no `libraries: =` line");

    println!("cargo:rustc-link-search={base}/lib/darwin");
    println!("cargo:rustc-link-lib=clang_rt.osx");
}