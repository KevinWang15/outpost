fn main() {
    // Plain Rust builds can still capture terminal sessions without Node.
    // Release builds include the isolated player next to the public SPA.
    println!("cargo::rustc-check-cfg=cfg(audit_assets)");
    println!("cargo::rerun-if-changed=../../dist/audit");
    let assets = ["review.js", "review.css"]
        .iter()
        .all(|file| std::path::Path::new("../../dist/audit").join(file).is_file());
    if assets {
        println!("cargo::rustc-cfg=audit_assets");
    } else if std::env::var_os("CARGO_FEATURE_EMBED_CLIENT").is_some() {
        panic!("Missing audit viewer. Run npm run build:client first.");
    }
    if std::env::var("TARGET").as_deref() == Ok("aarch64-apple-darwin") {
        // ONNX Runtime's Core ML code uses Clang's macOS version-check helper.
        println!("cargo::rustc-link-arg=-fapple-link-rtlib");
    }
}
