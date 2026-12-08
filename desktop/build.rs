fn main() {
    // HTML and PDF previews use the system's web view, which Desktop has on macOS and Windows.
    println!("cargo::rustc-check-cfg=cfg(web_view)");
    if matches!(std::env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("macos" | "windows")) {
        println!("cargo::rustc-cfg=web_view");
    }
    println!("cargo:rerun-if-changed=packaging/outpost.rc");
    println!("cargo:rerun-if-changed=packaging/outpost.ico");
    let mut bins = vec!["outpost"];
    if std::env::var_os("CARGO_FEATURE_ALL_IN_ONE").is_some() {
        bins.push("outpost-all-in-one");
    }
    embed_resource::compile_for(
        "packaging/outpost.rc",
        bins,
        embed_resource::ParamsIncludeDirs(["packaging"]),
    )
    .manifest_required()
    .expect("embed the Outpost executable icon");
}
