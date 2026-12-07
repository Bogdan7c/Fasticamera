//! build.rs: линкует `libaaudio.so` при сборке `android-shell` под Android.

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-lib=aaudio");
    }
}
