//! Where a chunk's CPU time goes: AES decrypt, LZMA or zstd decompress, SHA-1.
//!
//!   cargo run --release -p depot --features test-support --example chunkbench -- FILE [MiB]
//!
//! Cuts FILE (real game data) into 1 MiB chunks, builds each as Steam's CDN
//! sends it (VZip/LZMA and VZstd, then AES-256 symmetric encryption), and
//! times each step over all of them on one thread.

use depot::{chunk, crypto};
use std::io::Read;
use std::time::Instant;

const CHUNK: usize = 1 << 20;

fn vzip(plain: &[u8]) -> Vec<u8> {
    // Preset 6, the LZMA SDK's default, as Valve packs chunks (lzma-rs's
    // encoder made streams far slower to decode than Steam's).
    use std::io::Write;
    let opts = lzma_rust2::LzmaOptions::with_preset(6);
    let mut w = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &opts, Some(plain.len() as u64))
        .unwrap();
    w.write_all(plain).unwrap();
    let lz = w.finish().unwrap();
    // .lzma: 5 bytes of properties, u64 size, data. Valve: "VZa" + u32,
    // properties, data, u32 crc, u32 size, "zv".
    let mut out = b"VZa\0\0\0\0".to_vec();
    out.extend_from_slice(&lz[..5]);
    out.extend_from_slice(&lz[13..]);
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(plain.len() as u32).to_le_bytes());
    out.extend_from_slice(b"zv");
    out
}

fn vzstd(plain: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(zstd_safe::compress_bound(plain.len()));
    zstd_safe::compress(&mut frame, plain, 19).unwrap();
    let mut out = b"VSZa\0\0\0\0".to_vec();
    out.extend_from_slice(&frame);
    out.extend_from_slice(&[0; 15]);
    out
}

fn pkzip(plain: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        z.start_file(
            "z",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        z.write_all(plain).unwrap();
        z.finish().unwrap();
    }
    buf.into_inner()
}

fn time<T>(what: &str, bytes: usize, mut f: impl FnMut() -> T) -> T {
    let t = Instant::now();
    let out = f();
    let s = t.elapsed().as_secs_f64();
    println!(
        "{what:<16} {:>8.1} ms  {:>8.1} MB/s ({:.0} Mbit/s)",
        s * 1000.0,
        bytes as f64 / s / 1e6,
        bytes as f64 * 8.0 / s / 1e6
    );
    out
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: chunkbench FILE [MiB]");
    let mib: usize = args.next().map_or(32, |n| n.parse().unwrap());
    let mut data = Vec::new();
    std::fs::File::open(&path)
        .unwrap()
        .take((mib * CHUNK) as u64)
        .read_to_end(&mut data)
        .unwrap();
    let plains: Vec<&[u8]> = data.chunks(CHUNK).collect();
    let key = [7u8; 32];
    let total = data.len();
    println!(
        "{} chunks, {:.1} MB of {path}",
        plains.len(),
        total as f64 / 1e6
    );

    let lz: Vec<Vec<u8>> = plains.iter().map(|p| vzip(p)).collect();
    let zs: Vec<Vec<u8>> = plains.iter().map(|p| vzstd(p)).collect();
    let zp: Vec<Vec<u8>> = plains.iter().map(|p| pkzip(p)).collect();
    let lz_size: usize = lz.iter().map(Vec::len).sum();
    let zs_size: usize = zs.iter().map(Vec::len).sum();
    println!(
        "compressed: lzma {:.1} MB, zstd {:.1} MB",
        lz_size as f64 / 1e6,
        zs_size as f64 / 1e6
    );
    let lz_enc: Vec<Vec<u8>> = lz
        .iter()
        .map(|c| crypto::symmetric_encrypt(c, &key, [3; 16]))
        .collect();
    let zs_enc: Vec<Vec<u8>> = zs
        .iter()
        .map(|c| crypto::symmetric_encrypt(c, &key, [3; 16]))
        .collect();

    println!("(MB/s of decompressed data, one thread)");
    time("aes (lzma size)", total, || {
        for c in &lz_enc {
            crypto::symmetric_decrypt(c, &key).unwrap();
        }
    });
    time("lzma", total, || {
        for c in &lz {
            chunk::decompress(c).unwrap();
        }
    });
    time("zstd", total, || {
        for c in &zs {
            chunk::decompress(c).unwrap();
        }
    });
    time("zip (deflate)", total, || {
        for c in &zp {
            chunk::decompress(c).unwrap();
        }
    });
    let shas: Vec<Vec<u8>> = plains
        .iter()
        .map(|p| {
            use sha1::Digest;
            sha1::Sha1::digest(p).to_vec()
        })
        .collect();
    time("sha1", total, || {
        for (p, s) in plains.iter().zip(&shas) {
            assert!(chunk::verify(p, s));
        }
    });
    time("decode lzma all", total, || {
        for (c, s) in lz_enc.iter().zip(&shas) {
            let d = chunk::decode(c, &key).unwrap();
            assert!(chunk::verify(&d, s));
        }
    });
    time("decode zstd all", total, || {
        for (c, s) in zs_enc.iter().zip(&shas) {
            let d = chunk::decode(c, &key).unwrap();
            assert!(chunk::verify(&d, s));
        }
    });
}
