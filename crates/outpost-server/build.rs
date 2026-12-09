fn main() {
    if std::env::var("TARGET").as_deref() == Ok("aarch64-apple-darwin") {
        // ONNX Runtime's Core ML code uses Clang's macOS version-check helper.
        println!("cargo::rustc-link-arg=-fapple-link-rtlib");
    }
}
