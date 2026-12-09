# LZMA SDK decoder

The LZMA decoder of Igor Pavlov's LZMA SDK, as in 7-Zip 26.06
(https://github.com/ip7z/7zip, commit d3296e3), unchanged: `C/LzmaDec.c` and the
headers it needs, and on aarch64 the hand-written decoder loop
`Asm/arm64/LzmaDecOpt.S` (built with `Z7_LZMA_DEC_OPT`). Every file here is
public domain, as its header says.

Steam's VZip chunks are LZMA (LZMA1). On a Cortex-A73 the assembler loop
decodes them 1.5-1.7x faster than lzma-rust2 (see `examples/chunkbench.rs`).
`build.rs` compiles it; `src/chunk.rs` calls `LzmaDecode`.
