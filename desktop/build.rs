fn main() {
    // HTML and PDF previews use the system's web view, which Desktop has on macOS and Windows.
    println!("cargo::rustc-check-cfg=cfg(web_view)");
    if matches!(std::env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("macos" | "windows")) {
        println!("cargo::rustc-cfg=web_view");
    }
    println!("cargo:rerun-if-changed=packaging/outpost.rc");
    println!("cargo:rerun-if-changed=packaging/outpost.ico");
    embed_resource::compile_for(
        "packaging/outpost.rc",
        ["outpost"],
        embed_resource::ParamsIncludeDirs(["packaging"]),
    )
    .manifest_required()
    .expect("embed the Outpost executable icon");
}
