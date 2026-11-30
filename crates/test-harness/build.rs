//! Exports Cargo's compile target to the fixtures, which cache stand-ins the launcher built
//! with the same target selects.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Cargo sets TARGET for every build script.
    let target = std::env::var("TARGET").expect("Cargo sets TARGET");
    println!("cargo:rustc-env=WINTER_TARGET={target}");
}
