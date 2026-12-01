//! Exports Cargo's compile target to the launcher, which selects cached components by it, and ad-hoc signs the
//! x86_64 macOS executable at link time. Release archives (cargo-dist) and `cargo dev check` both build through this
//! script, so the signature holds for every build. A link argument here survives `RUSTFLAGS` and
//! `CARGO_ENCODED_RUSTFLAGS`, which replace config `rustflags`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Cargo sets TARGET for every build script.
    let target = std::env::var("TARGET").expect("Cargo sets TARGET");
    println!("cargo:rustc-env=WINTER_TARGET={target}");
    if target == "x86_64-apple-darwin" {
        println!("cargo:rustc-link-arg-bins=-Wl,-adhoc_codesign");
    }
}
