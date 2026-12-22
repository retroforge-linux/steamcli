//! Chunk decoding: decrypt, then decompress (VZip/LZMA, VZstd, or plain zip).

use crate::{Error, Result, crypto};
use sha1::{Digest, Sha1};
use std::io::Read;

const MAX_CHUNK_SIZE: usize = 32 * 1024 * 1024;
const MAX_PREALLOC: usize = 1024 * 1024;

pub fn decode(raw: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let plain = crypto::symmetric_decrypt(raw, key)?;
    decompress(&plain)
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    if data.starts_with(b"VSZa") {
        tracing::trace!(format = "zstd", "chunk");
        vzstd(data)
    } else if data.starts_with(b"VZa") {
        tracing::trace!(format = "lzma", "chunk");
        vzip(data)
    } else if data.starts_with(b"PK") {
        tracing::trace!(format = "zip", "chunk");
        pkzip(data)
    } else {
        Err(Error::Format("unknown chunk compression".into()))
    }
}

/// Valve's LZMA wrapper: "VZa" + u32 + 5 bytes of LZMA properties + data,
/// footer: u32 crc32, u32 uncompressed size, "zv".
fn vzip(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 7 + 5 + 10 || !data.ends_with(b"zv") {
        return Err(Error::Format("bad VZip chunk".into()));
    }
    let footer = &data[data.len() - 10..];
    let size = u32::from_le_bytes(footer[4..8].try_into().unwrap()) as u64;
    if size > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("vzip chunk exceeds 32 MiB limit".into()));
    }
    lzma_sdk::decode(&data[7..12], &data[12..data.len() - 10], size as usize)
}

/// The LZMA SDK's decoder (lzma-sdk/, built by build.rs): on aarch64 its
/// assembler loop, 1.5-1.7x lzma-rust2 on an ARM handheld.
mod lzma_sdk {
    use crate::{Error, Result};
    use std::alloc::{Layout, alloc, dealloc};
    use std::ffi::c_void;

    #[repr(C)]
    struct ISzAlloc {
        alloc: unsafe extern "C" fn(*const ISzAlloc, usize) -> *mut c_void,
        free: unsafe extern "C" fn(*const ISzAlloc, *mut c_void),
    }

    unsafe extern "C" {
        /// LzmaDec.h: decodes a whole LZMA stream from memory into `dest`.
        fn LzmaDecode(
            dest: *mut u8,
            dest_len: *mut usize,
            src: *const u8,
            src_len: *mut usize,
            props: *const u8,
            props_size: u32,
            finish_mode: i32,
            status: *mut i32,
            alloc: *const ISzAlloc,
        ) -> i32;
    }

    const FINISH_ANY: i32 = 0;
    /// The size sits in front of each block the SDK asks for (its probability
    /// tables): 16 bytes keep the block 16-aligned.
    const HEADER: usize = 16;

    unsafe extern "C" fn sdk_alloc(_: *const ISzAlloc, size: usize) -> *mut c_void {
        let Ok(layout) = Layout::from_size_align(size.saturating_add(HEADER), HEADER) else {
            return std::ptr::null_mut();
        };
        // SAFETY: the layout is never zero-sized (HEADER > 0).
        let base = unsafe { alloc(layout) };
        if base.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: base holds HEADER bytes, aligned for usize, ahead of the block.
        unsafe {
            base.cast::<usize>().write(size);
            base.add(HEADER).cast()
        }
    }

    unsafe extern "C" fn sdk_free(_: *const ISzAlloc, block: *mut c_void) {
        if block.is_null() {
            return;
        }
        // SAFETY: block came from sdk_alloc, which put its size HEADER bytes ahead.
        unsafe {
            let base = block.cast::<u8>().sub(HEADER);
            let size = base.cast::<usize>().read();
            dealloc(
                base,
                Layout::from_size_align_unchecked(size + HEADER, HEADER),
            );
        }
    }

    static ALLOC: ISzAlloc = ISzAlloc {
        alloc: sdk_alloc,
        free: sdk_free,
    };

    /// Exactly `size` bytes from raw LZMA data (`props`: its 5 property bytes).
    /// The output buffer is the decoder's dictionary: nothing else is allocated
    /// but its probability tables (at most a few MiB, from the properties).
    pub(super) fn decode(props: &[u8], body: &[u8], size: usize) -> Result<Vec<u8>> {
        let mut out = Vec::<u8>::with_capacity(size);
        let (mut out_len, mut in_len, mut status) = (size, body.len(), 0i32);
        // SAFETY: out has room for `size` bytes and the decoder writes at most
        // out_len = size of them; it reads at most in_len bytes of body and the
        // 5 bytes of props; ALLOC lives for the whole program.
        let res = unsafe {
            LzmaDecode(
                out.as_mut_ptr(),
                &mut out_len,
                body.as_ptr(),
                &mut in_len,
                props.as_ptr(),
                props.len() as u32,
                FINISH_ANY,
                &mut status,
                &ALLOC,
            )
        };
        if res != 0 || out_len != size {
            return Err(Error::Format(format!(
                "lzma: error {res}, {out_len} of {size} bytes"
            )));
        }
        // SAFETY: the decoder wrote all `size` bytes.
        unsafe { out.set_len(size) };
        Ok(out)
    }
}

/// Valve's zstd wrapper: "VSZa" + u32 crc, then a zstd frame, then a footer.
/// Decoded in one call into a buffer of the frame's own size, so a frame can't
/// make the decoder allocate a window of its choosing.
fn vzstd(data: &[u8]) -> Result<Vec<u8>> {
    let failed = |code| Error::Format(format!("zstd: {}", zstd_safe::get_error_name(code)));
    let payload = data
        .get(8..)
        .ok_or_else(|| Error::Format("bad VZstd chunk".into()))?;
    let frame = &payload[..zstd_safe::find_frame_compressed_size(payload).map_err(failed)?];
    let size = match zstd_safe::get_frame_content_size(frame) {
        Ok(Some(size)) => size,
        // The header doesn't say: room for the largest chunk, and an error past it.
        Ok(None) => MAX_CHUNK_SIZE as u64,
        Err(_) => return Err(Error::Format("bad VZstd chunk".into())),
    };
    if size > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("vzstd chunk exceeds 32 MiB limit".into()));
    }
    let mut out = Vec::with_capacity(size as usize);
    zstd_safe::decompress(&mut out, frame).map_err(failed)?;
    Ok(out)
}

fn pkzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|e| Error::Format(format!("zip: {e}")))?;
    let file = archive
        .by_index(0)
        .map_err(|e| Error::Format(format!("zip: {e}")))?;
    if file.size() > MAX_CHUNK_SIZE as u64 {
        return Err(Error::Format("zip chunk exceeds 32 MiB limit".into()));
    }
    let mut out = Vec::with_capacity((file.size() as usize).min(MAX_PREALLOC));
    file.take(MAX_CHUNK_SIZE as u64 + 1).read_to_end(&mut out)?;
    if out.len() > MAX_CHUNK_SIZE {
        return Err(Error::Format("zip chunk exceeds 32 MiB limit".into()));
    }
    Ok(out)
}

/// A chunk's id is the 20-byte SHA-1 of its decompressed bytes.
pub fn verify(data: &[u8], sha: &[u8]) -> bool {
    sha.len() == 20 && Sha1::digest(data).as_slice() == sha
}

#[cfg(test)]
mod verify_tests {
    use super::*;

    #[test]
    fn verify_rejects_empty_or_wrong_len_sha() {
        assert!(!verify(b"chunk payload", &[]));
        assert!(!verify(b"", &[]));
        let full = Sha1::digest(b"chunk payload");
        assert!(!verify(b"chunk payload", &full[..19]));
        assert!(!verify(b"chunk payload", &[0u8; 20]));
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_zip_chunk() {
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
            z.write_all(b"chunk payload").unwrap();
            z.finish().unwrap();
        }
        let key = [9u8; 32];
        let enc = crate::crypto::symmetric_encrypt(buf.get_ref(), &key, [1u8; 16]);
        let out = decode(&enc, &key).unwrap();
        assert_eq!(out, b"chunk payload");
        assert!(verify(&out, Sha1::digest(b"chunk payload").as_slice()));
    }

    #[test]
    fn rejects_oversized_and_truncated_chunks() {
        use std::io::Write;
        assert!(decompress(b"VSZa12").is_err());

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file(
                "z",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            let block = vec![0u8; 1024 * 1024];
            for _ in 0..33 {
                z.write_all(&block).unwrap();
            }
            z.finish().unwrap();
        }
        assert!(
            decompress(buf.get_ref()).is_err(),
            "zip chunk > 32 MiB must fail"
        );

        let mut vzip_bad = vec![b'V', b'Z', b'a', 0, 0, 0, 0, 0x5d, 0, 0, 0x10, 0, 0];
        vzip_bad.extend_from_slice(&0u32.to_le_bytes());
        vzip_bad.extend_from_slice(&(33u32 * 1024 * 1024).to_le_bytes());
        vzip_bad.extend_from_slice(b"zv");
        assert!(
            decompress(&vzip_bad).is_err(),
            "vzip chunk > 32 MiB must fail"
        );
    }

    /// Valve's VZip wrapper around a raw LZMA stream of `plain`.
    fn vzip_of(plain: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let opts = lzma_rust2::LzmaOptions::with_preset(6);
        let mut w =
            lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &opts, Some(plain.len() as u64))
                .unwrap();
        w.write_all(plain).unwrap();
        let lz = w.finish().unwrap();
        // .lzma: 5 bytes of properties, u64 size, data.
        let mut out = b"VZa\0\0\0\0".to_vec();
        out.extend_from_slice(&lz[..5]);
        out.extend_from_slice(&lz[13..]);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        out.extend_from_slice(b"zv");
        out
    }

    /// Deterministic noise (xorshift64), for incompressible test data.
    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    }

    #[test]
    fn decodes_lzma_chunks() {
        let key = [5u8; 32];
        let text: Vec<u8> = b"steam depot chunk "
            .iter()
            .copied()
            .cycle()
            .take(3 << 20)
            .collect();
        for plain in [
            vec![7u8],
            noise(1000, 1),
            noise(1 << 20, 2),
            text.clone(),
            [noise(300_000, 3), text[..700_000].to_vec()].concat(),
        ] {
            let enc = crate::crypto::symmetric_encrypt(&vzip_of(&plain), &key, [2u8; 16]);
            let out = decode(&enc, &key).unwrap();
            assert_eq!(out.len(), plain.len());
            assert!(out == plain, "lzma round trip of {} bytes", plain.len());
        }
    }

    /// Valve's VZstd wrapper around one zstd frame, footer included.
    fn vzstd_of(frame: &[u8]) -> Vec<u8> {
        let mut out = b"VSZa\0\0\0\0".to_vec();
        out.extend_from_slice(frame);
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(b"zsv");
        out
    }

    fn zstd_frame(plain: &[u8], level: i32, with_size: bool) -> Vec<u8> {
        use zstd_safe::{CCtx, CParameter};
        let mut c = CCtx::create();
        c.set_parameter(CParameter::CompressionLevel(level))
            .unwrap();
        c.set_parameter(CParameter::ContentSizeFlag(with_size))
            .unwrap();
        let mut out = Vec::with_capacity(zstd_safe::compress_bound(plain.len()));
        c.compress2(&mut out, plain).unwrap();
        out
    }

    #[test]
    fn decodes_zstd_chunks() {
        let key = [6u8; 32];
        let text: Vec<u8> = b"steam depot chunk "
            .iter()
            .copied()
            .cycle()
            .take(3 << 20)
            .collect();
        for plain in [
            Vec::new(),
            vec![7u8],
            noise(1 << 20, 5),
            [noise(300_000, 6), text[..700_000].to_vec()].concat(),
            text,
        ] {
            for (level, with_size) in [(3, true), (19, true), (3, false)] {
                let chunk = vzstd_of(&zstd_frame(&plain, level, with_size));
                let enc = crate::crypto::symmetric_encrypt(&chunk, &key, [4u8; 16]);
                assert!(
                    decode(&enc, &key).unwrap() == plain,
                    "zstd -{level}, {} bytes",
                    plain.len()
                );
            }
        }
    }

    #[test]
    fn rejects_broken_and_oversized_zstd_chunks() {
        let frame = zstd_frame(&noise(200_000, 7), 3, true);
        assert!(
            decompress(&vzstd_of(&frame[..frame.len() / 2])).is_err(),
            "cut short"
        );
        assert!(decompress(&vzstd_of(b"not a zstd frame")).is_err());
        let mut damaged = frame.clone();
        damaged[4..12].fill(0xff);
        assert!(decompress(&vzstd_of(&damaged)).is_err(), "damaged header");
        // 33 MiB from a few KB, with and without the size in the header.
        let big = vec![0u8; 33 << 20];
        for with_size in [true, false] {
            assert!(decompress(&vzstd_of(&zstd_frame(&big, 3, with_size))).is_err());
        }
    }

    #[test]
    fn rejects_broken_lzma_chunks() {
        let chunk = vzip_of(&noise(200_000, 4));
        // The body cut short: the decoder runs out of input.
        let mut cut = chunk[..chunk.len() / 2].to_vec();
        cut.extend_from_slice(&chunk[chunk.len() - 10..]);
        assert!(decompress(&cut).is_err());
        // A footer size past the stream's end.
        let mut long = chunk.clone();
        let n = long.len();
        long[n - 6..n - 2].copy_from_slice(&400_000u32.to_le_bytes());
        assert!(decompress(&long).is_err());
        // Properties no LZMA stream has (lc+lp+pb byte >= 225).
        let mut props = chunk.clone();
        props[7] = 230;
        assert!(decompress(&props).is_err());
    }

    #[test]
    fn survives_garbage_lzma_bodies() {
        // Random bodies behind valid properties: an error or some bytes, never a crash.
        for i in 0..3000u64 {
            let body = noise(1 + (i as usize * 37) % 4096, i + 11);
            let size = 1 + (i as u32 * 7919) % 65_536;
            let mut chunk = b"VZa\0\0\0\0".to_vec();
            chunk.extend_from_slice(&[0x5d, 0, 0, 0x10, 0]);
            chunk.extend_from_slice(&body);
            chunk.extend_from_slice(&[0; 4]);
            chunk.extend_from_slice(&size.to_le_bytes());
            chunk.extend_from_slice(b"zv");
            if let Ok(out) = decompress(&chunk) {
                assert_eq!(out.len(), size as usize);
            }
        }
    }
}
