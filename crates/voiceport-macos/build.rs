use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/local_runtime");
    println!("cargo:rustc-check-cfg=cfg(voiceport_swift)");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rerun-if-env-changed=SDKROOT");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    if arch == "arm64" {
        // Use only the five signed dylibs from the pinned upstream npm tarball.
        // No package scripts, network requests, or archive-controlled output paths.
        let archive = "src/local_runtime/transcribe/darwin-arm64-metal-0.4.1.tgz";
        let digest = Command::new("/usr/bin/shasum")
            .args(["-a", "256", archive])
            .output()
            .expect("shasum");
        assert!(
            digest.status.success()
                && digest.stdout.starts_with(
                    b"f2825eb53a28ffc1ab5c12ad4fd1108f2e17e2ad3c4bc2dcb1c1c391edba890a "
                ),
            "unexpected transcribe.cpp archive"
        );
        for name in [
            "libtranscribe",
            "libggml",
            "libggml-base",
            "libggml-cpu",
            "libggml-metal",
        ] {
            let member = format!("{name}.dylib");
            let result = Command::new("/usr/bin/tar")
                .args(["-xOf", archive, &format!("package/{member}")])
                .output()
                .expect("tar");
            assert!(
                result.status.success() && !result.stdout.is_empty(),
                "{member}"
            );
            std::fs::write(out.join(member), result.stdout).expect("stage transcribe.cpp");
        }
    }
    let object = out.join("local_runtime.o");
    assert!(
        Command::new("/usr/bin/clang++")
            .args([
                "-std=c++17",
                "-mmacosx-version-min=13.0",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-arch",
                arch,
                "-c",
                "src/local_runtime/bridge.cc",
                "-o"
            ])
            .arg(&object)
            .status()
            .expect("macOS Command Line Tools clang")
            .success()
    );
    assert!(
        Command::new("/usr/bin/ar")
            .arg("rcs")
            .arg(out.join("libvoiceport_local.a"))
            .arg(object)
            .status()
            .expect("macOS Command Line Tools ar")
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=voiceport_local");
    println!("cargo:rustc-link-lib=c++");
    build_swift(&out, arch);
}

fn build_swift(out: &std::path::Path, arch: &str) {
    let sdk = Command::new("/usr/bin/xcrun")
        .arg("--show-sdk-version")
        .output()
        .expect("macOS SDK version");
    assert!(sdk.status.success(), "cannot determine macOS SDK version");
    let version = String::from_utf8(sdk.stdout).expect("macOS SDK version");
    let major = version
        .trim()
        .split('.')
        .next()
        .unwrap()
        .parse::<u32>()
        .expect("macOS SDK major version");
    if major < 26 {
        return;
    }
    let mut archive = Command::new("/usr/bin/ar");
    archive.arg("rcs").arg(out.join("libvoiceport_swift.a"));
    for bridge in ["translation", "rewrite"] {
        let object = out.join(format!("{bridge}.o"));
        assert!(
            Command::new("/usr/bin/xcrun")
                .args([
                    "swiftc",
                    "-parse-as-library",
                    "-emit-object",
                    "-swift-version",
                    "6",
                    "-target",
                ])
                .arg(format!("{arch}-apple-macosx13.0"))
                // Keep framework autolink for rlib consumers. The deployment target
                // predates both frameworks, so ld weak-links them there.
                .arg(format!("src/local_runtime/{bridge}.swift"))
                .arg("-o")
                .arg(&object)
                .status()
                .expect("Swift compiler")
                .success(),
            "failed to compile {bridge}.swift"
        );
        archive.arg(object);
    }
    assert!(archive.status().expect("ar").success());
    println!("cargo:rustc-cfg=voiceport_swift");
    println!("cargo:swift=1");
    println!("cargo:rustc-link-lib=static=voiceport_swift");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,Translation");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}
