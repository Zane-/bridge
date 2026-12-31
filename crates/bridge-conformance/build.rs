//! Compiles the test contract with pure-Rust tooling, so no `protoc` is needed.

use std::{env, error::Error, fs, path::PathBuf};

use prost::Message;

const SCHEMA_DIR: &str = "../../conformance/context/schema";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={SCHEMA_DIR}");
    let descriptors = protox::compile(["context_test.proto"], [SCHEMA_DIR])?;
    let out = PathBuf::from(env::var("OUT_DIR")?);
    fs::write(out.join("descriptors.bin"), descriptors.encode_to_vec())?;
    prost_build::Config::new().compile_fds(descriptors)?;
    Ok(())
}
