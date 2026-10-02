#![allow(unsafe_code)]

use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    println!("cargo:rerun-if-changed=build.rs");
    for framework in ["IOKit", "CoreFoundation", "DiskArbitration"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }

    if env::var_os("LIBCLANG_PATH").is_none() {
        let clang = Command::new("xcrun")
            .args(["--find", "clang"])
            .output()
            .expect("xcrun must locate the Apple clang toolchain");
        assert!(clang.status.success(), "xcrun could not locate clang");
        let clang_path = PathBuf::from(
            String::from_utf8(clang.stdout)
                .expect("clang path is UTF-8")
                .trim(),
        );
        let lib = clang_path
            .parent()
            .expect("clang has a parent")
            .parent()
            .expect("clang has a toolchain root")
            .join("lib");
        // The build script sets this before bindgen loads libclang.
        unsafe { env::set_var("LIBCLANG_PATH", lib) };
    }

    let sdk = Command::new("xcrun")
        .arg("--show-sdk-path")
        .output()
        .expect("xcrun must locate the macOS SDK");
    assert!(sdk.status.success(), "xcrun could not locate the macOS SDK");
    let sdk_path = String::from_utf8(sdk.stdout).expect("SDK path is UTF-8");
    let bindings = bindgen::Builder::default()
        .header_contents(
            "apple_ffi.h",
            "#include <CoreFoundation/CoreFoundation.h>\n\
             #include <DiskArbitration/DiskArbitration.h>\n\
             #include <IOKit/IOCFPlugIn.h>\n\
             #include <IOKit/IOBSD.h>\n\
             #include <IOKit/IOKitLib.h>\n\
             #include <IOKit/scsi/SCSITaskLib.h>\n\
             #include <IOKit/storage/IOMedia.h>\n",
        )
        .clang_args(["-isysroot", sdk_path.trim()])
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .allowlist_function("(CF|IO|DA|DASession|DADisk|DADissenter).*|IODestroyPlugInInterface")
        .allowlist_type("(CF|IO|DA|DASession|DADisk|DADissenter|MMC|SCSI).*|Boolean|DarwinBoolean|HRESULT|LPVOID")
        .allowlist_var("(kCF|kIO|kDA|kSCSI).*|KERN_SUCCESS|S_OK")
        .generate_comments(false)
        .layout_tests(false)
        .generate()
        .expect("Apple framework bindings must generate");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    bindings
        .write_to_file(out.join("apple_ffi.rs"))
        .expect("bindings must be writable");
}
