//! Build script: the version shown to people.
//!
//! The third number of the version in `Cargo.toml` is the build number. Semver allows no
//! leading zeros, so the manifest has `0.8.1`, and the program shows `0.8.001`: this way
//! the numbers of one branch line up and compare at a glance.

use std::env::{self, VarError};

fn main() -> Result<(), VarError> {
    let major = env::var("CARGO_PKG_VERSION_MAJOR")?;
    let minor = env::var("CARGO_PKG_VERSION_MINOR")?;
    let build = env::var("CARGO_PKG_VERSION_PATCH")?;
    println!("cargo:rustc-env=DISP_VERSION={major}.{minor}.{build:0>3}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    Ok(())
}
