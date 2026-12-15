fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rerun-if-changed=ios/Documents.m");
        println!("cargo:rerun-if-changed=ios/Composer.m");
        println!("cargo:rerun-if-changed=ios/Dictation.m");
        cc::Build::new()
            .file("ios/Documents.m")
            .file("ios/Composer.m")
            .file("ios/Dictation.m")
            .flag("-fobjc-arc")
            .compile("outpost_uikit");
        println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
        println!("cargo:rustc-link-lib=framework=Speech");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
    }
}
