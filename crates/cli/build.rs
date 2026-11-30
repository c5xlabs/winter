//! Exports Cargo's compile target to the launcher, which selects cached components by it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Cargo sets TARGET for every build script.
    let target = std::env::var("TARGET").expect("Cargo sets TARGET");
    println!("cargo:rustc-env=WINTER_TARGET={target}");
}
