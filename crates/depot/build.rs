//! Builds the LZMA SDK decoder (lzma-sdk/), with its ARM64 assembler loop on aarch64.

fn main() {
    let sdk = "lzma-sdk";
    println!("cargo:rerun-if-changed={sdk}");
    let mut build = cc::Build::new();
    build
        .file(format!("{sdk}/C/LzmaDec.c"))
        .include(format!("{sdk}/C"))
        .opt_level(2)
        .warnings(false);
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
        build
            .define("Z7_LZMA_DEC_OPT", None)
            .file(format!("{sdk}/Asm/arm64/LzmaDecOpt.S"))
            .include(format!("{sdk}/Asm/arm64"));
    }
    build.compile("lzmasdk");
}
