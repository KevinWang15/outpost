fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("ios") {
        println!("cargo:rerun-if-changed=ios/Documents.m");
        println!("cargo:rerun-if-changed=ios/Editor.m");
        println!("cargo:rerun-if-changed=ios/Dictation.m");
        println!("cargo:rerun-if-changed=ios/Notifications.m");
        println!("cargo:rustc-link-lib=framework=UserNotifications");
        println!("cargo:rustc-link-lib=framework=WebKit");
        cc::Build::new()
            .file("ios/Notifications.m")
            .file("ios/Documents.m")
            .file("ios/Editor.m")
            .file("ios/Dictation.m")
            .flag("-fobjc-arc")
            .compile("outpost_uikit");
        println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
        println!("cargo:rustc-link-lib=framework=Speech");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
    }
}
