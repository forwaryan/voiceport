fn main() {
    // Cargo does not propagate the macOS crate's linker arguments to its consumers.
    if std::env::var_os("DEP_VOICEPORT_MACOS_SWIFT").is_some() {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
