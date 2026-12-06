// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;

use x11rb::connection::Connection;
use x11rb::protocol::shm::{ConnectionExt, Seg};
use x11rb::protocol::xproto::{Drawable, ImageFormat, ImageOrder, Pixmap};
use x11rb::rust_connection::RustConnection;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const CHUNK: usize = 64 * 1024;

pub fn supported(conn: &RustConnection) -> bool {
    if std::env::var_os("QGSP_NO_SHM").is_some() {
        return false;
    }

    let format_ok = conn
        .setup()
        .pixmap_formats
        .iter()
        .any(|f| f.depth == 32 && f.bits_per_pixel == 32 && f.scanline_pad == 32);

    if !format_ok {
        return false;
    }

    conn.shm_query_version()
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|v| {
            v.shared_pixmaps
                && v.pixmap_format == u8::from(ImageFormat::Z_PIXMAP)
                && (v.major_version > 1 || (v.major_version == 1 && v.minor_version >= 2))
        })
}

pub fn alpha_table(opacity: f32) -> [u8; 256] {
    std::array::from_fn(|i| (i as f32 * opacity).round() as u8)
}

#[inline(always)]
fn multiply_alpha(color: u8, alpha: u8) -> u8 {
    let v = u16::from(color) * u16::from(alpha) + 128;

    ((v + (v >> 8)) >> 8) as u8
}

fn pack_pixels_scalar(rgba: &[u8], output: &mut Vec<u8>, table: &[u8; 256], little_endian: bool) {
    output.clear();

    for p in rgba.chunks_exact(4) {
        let a = table[p[3] as usize];

        let (r, g, b) = if a == 255 {
            (p[0], p[1], p[2])
        } else if a == 0 {
            (0, 0, 0)
        } else {
            (
                multiply_alpha(p[0], a),
                multiply_alpha(p[1], a),
                multiply_alpha(p[2], a),
            )
        };

        if little_endian {
            output.extend_from_slice(&[b, g, r, a]);
        } else {
            output.extend_from_slice(&[a, r, g, b]);
        }
    }
}

pub fn create_pixmap(
    conn: &RustConnection,
    drawable: Drawable,
    pixmap: Pixmap,
    width: u16,
    height: u16,
    pixels: &[u8],
    opacity: f32,
) -> Result<Seg> {
    let size = usize::from(width)
        .checked_mul(usize::from(height))
        .and_then(|n| n.checked_mul(4))
        .ok_or("Image size overflow")?;

    if size == 0 || pixels.len() != size {
        return Err("Invalid shared image dimensions".into());
    }

    // Anonymous RAM-backed file.
    // No named temporary file and no filesystem storage.
    let fd = rustix::fs::memfd_create(c"qgsp-pixels", rustix::fs::MemfdFlags::CLOEXEC)?;

    let mut file = File::from(fd);

    let little_endian = conn.setup().image_byte_order == ImageOrder::LSB_FIRST;

    let table = alpha_table(opacity);

    let direct = std::env::var_os("QGSP_SHM_WRITE").is_none();
    let mapped = direct && write_mapped(&file, pixels, &table, little_endian).is_ok();
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if std::env::var_os("QGSP_TRACE").is_some()
        && !REPORTED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        eprintln!(
            "QGSP shared pixel writes: {}",
            if mapped { "mapped" } else { "chunked" }
        );
    }
    if !mapped {
        let mut buffer = Vec::with_capacity(CHUNK);

        // Use only 64 KiB of conversion scratch memory.
        for chunk in pixels.chunks(CHUNK) {
            pack_pixels(chunk, &mut buffer, &table, little_endian);

            file.write_all(&buffer)?;
        }

        drop(buffer);
    }

    let segment = conn.generate_id()?;

    let fd: OwnedFd = file.into();

    conn.shm_attach_fd(segment, fd, false)?.check()?;

    let result = (|| -> Result<()> {
        conn.shm_create_pixmap(pixmap, drawable, width, height, 32, segment, 0)?
            .check()?;

        Ok(())
    })();

    if let Err(error) = result {
        if let Ok(cookie) = conn.shm_detach(segment) {
            let _ = cookie.check();
        }

        return Err(error);
    }

    // The X server owns the shared pixmap.
    // Keep the segment attached until the pixmap is freed.
    Ok(segment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_pixels() {
        let mut output = Vec::new();

        pack_pixels(&[255, 100, 25, 255], &mut output, &alpha_table(1.0), true);

        assert_eq!(output, [25, 100, 255, 255]);
    }

    #[test]
    fn transparent_pixels() {
        let mut output = Vec::new();

        pack_pixels(&[255, 100, 25, 0], &mut output, &alpha_table(1.0), true);

        assert_eq!(output, [0, 0, 0, 0]);
    }

    #[test]
    fn partial_opacity() {
        let mut output = Vec::new();

        pack_pixels(&[255, 100, 0, 255], &mut output, &alpha_table(0.5), true);

        assert_eq!(output, [0, 50, 128, 128]);
    }

    #[test]
    fn big_endian() {
        let mut output = Vec::new();

        pack_pixels(&[255, 100, 25, 255], &mut output, &alpha_table(1.0), false);

        assert_eq!(output, [255, 255, 100, 25]);
    }

    #[test]
    fn exact_alpha_multiplication() {
        for c in 0..=255u8 {
            for a in 0..=255u8 {
                let expected = (u32::from(c) * u32::from(a) + 127) / 255;

                assert_eq!(multiply_alpha(c, a), expected as u8);
            }
        }
    }
}

pub fn pack_pixels(rgba: &[u8], output: &mut Vec<u8>, table: &[u8; 256], little_endian: bool) {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

        let enabled = *ENABLED.get_or_init(|| std::env::var_os("QGSP_SCALAR_PIXELS").is_none());

        if enabled && table.iter().copied().eq(0u8..=255) {
            pack_neon(rgba, output, little_endian);
            return;
        }
    }

    pack_pixels_scalar(rgba, output, table, little_endian);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn pack_neon(rgba: &[u8], output: &mut Vec<u8>, little_endian: bool) {
    output.resize(rgba.len() / 4 * 4, 0);
    pack_neon_into(rgba, output, little_endian);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn pack_neon_into(rgba: &[u8], output: &mut [u8], little_endian: bool) {
    use std::arch::aarch64::*;

    #[inline]
    #[target_feature(enable = "neon")]
    fn rounded(value: uint16x8_t) -> uint8x8_t {
        let v = vaddq_u16(value, vdupq_n_u16(128));

        vshrn_n_u16::<8>(vaddq_u16(v, vshrq_n_u16::<8>(v)))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn premultiply(color: uint8x16_t, alpha: uint8x16_t) -> uint8x16_t {
        let low = vmull_u8(vget_low_u8(color), vget_low_u8(alpha));

        let high = vmull_high_u8(color, alpha);

        vcombine_u8(rounded(low), rounded(high))
    }

    let len = rgba.len() / 4 * 4;
    let bulk = len / 64 * 64;

    // Reuse existing storage without clearing it.
    assert_eq!(output.len(), len);

    for offset in (0..bulk).step_by(64) {
        unsafe {
            let rgba = vld4q_u8(rgba.as_ptr().add(offset));

            let mut r = rgba.0;
            let mut g = rgba.1;
            let mut b = rgba.2;
            let a = rgba.3;

            // Opaque JPEGs and PNGs need no multiplication.
            if vminvq_u8(a) != 255 {
                r = premultiply(r, a);
                g = premultiply(g, a);
                b = premultiply(b, a);
            }

            let result = if little_endian {
                uint8x16x4_t(b, g, r, a)
            } else {
                uint8x16x4_t(a, r, g, b)
            };

            vst4q_u8(output.as_mut_ptr().add(offset), result);
        }
    }

    // Remaining pixels, when not divisible by 16.
    for (p, dst) in rgba[bulk..len]
        .chunks_exact(4)
        .zip(output[bulk..].chunks_exact_mut(4))
    {
        let a = p[3];
        let r = multiply_alpha(p[0], a);
        let g = multiply_alpha(p[1], a);
        let b = multiply_alpha(p[2], a);

        if little_endian {
            dst.copy_from_slice(&[b, g, r, a]);
        } else {
            dst.copy_from_slice(&[a, r, g, b]);
        }
    }
}

#[cfg(all(test, target_arch = "aarch64", target_feature = "neon"))]
#[test]
fn neon_matches_scalar() {
    let mut pixels = Vec::new();

    // Exercise every possible color/alpha combination.
    for a in 0..=255u8 {
        for c in 0..=255u8 {
            pixels.extend_from_slice(&[c, 255 - c, c / 2, a]);
        }
    }

    let table = alpha_table(1.0);

    let mut expected = Vec::new();
    let mut actual = Vec::new();

    for endian in [true, false] {
        for len in [0, 4, 60, 64, 68, 65536, 65540, pixels.len()] {
            pack_pixels_scalar(&pixels[..len], &mut expected, &table, endian);

            pack_neon(&pixels[..len], &mut actual, endian);

            assert_eq!(expected, actual);
        }

        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }

        pack_pixels_scalar(&pixels, &mut expected, &table, endian);

        pack_neon(&pixels, &mut actual, endian);

        assert_eq!(expected, actual);

        // Restore the alpha combinations.
        for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
            p[3] = (i / 256) as u8;
        }
    }
}

// The file is newly created by create_pixmap, is not shared with X11 yet,
// and has no other mappings. A mutable slice is exclusive until unmapping.
fn write_mapped(
    file: &File,
    pixels: &[u8],
    table: &[u8; 256],
    little_endian: bool,
) -> std::io::Result<()> {
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    struct Mapping {
        ptr: *mut std::ffi::c_void,
        len: usize,
    }
    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: this is the exact address and length returned by mmap.
            let _ = unsafe { munmap(self.ptr, self.len) };
        }
    }
    let len = pixels.len();
    assert!(len > 0 && len % 4 == 0);
    file.set_len(len as u64)?;
    // SAFETY: new file, correct length, no other mappings or concurrent users.
    let ptr = unsafe {
        mmap(
            std::ptr::null_mut(),
            len,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::SHARED,
            file,
            0,
        )
    }?;
    let mapping = Mapping { ptr, len };
    {
        // SAFETY: mmap succeeded and all len bytes are initialized (memfd is
        // zero-filled). No other process owns this mapping during conversion.
        let dst = unsafe { std::slice::from_raw_parts_mut(mapping.ptr.cast::<u8>(), mapping.len) };
        pack_into(pixels, dst, table, little_endian);
    }
    drop(mapping);
    // MAP_SHARED writes are visible to the X server after fd handoff.
    // No disk flush or additional pixel transfer is needed.
    Ok(())
}

fn pack_into(pixels: &[u8], dst: &mut [u8], table: &[u8; 256], little_endian: bool) {
    assert_eq!(pixels.len(), dst.len());
    assert_eq!(pixels.len() % 4, 0);
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| std::env::var_os("QGSP_SCALAR_PIXELS").is_none());
        if enabled && table.iter().copied().eq(0u8..=255) {
            pack_neon_into(pixels, dst, little_endian);
            return;
        }
    }
    for (p, d) in pixels.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let a = table[p[3] as usize];
        let (r, g, b) = if a == 255 {
            (p[0], p[1], p[2])
        } else if a == 0 {
            (0, 0, 0)
        } else {
            (
                multiply_alpha(p[0], a),
                multiply_alpha(p[1], a),
                multiply_alpha(p[2], a),
            )
        };
        d.copy_from_slice(&if little_endian {
            [b, g, r, a]
        } else {
            [a, r, g, b]
        });
    }
}

#[cfg(test)]
mod mapped_tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};
    #[test]
    fn mapped_pixels_match_original() {
        let mut pixels = Vec::new();
        for a in 0..=255u8 {
            for c in 0..=255u8 {
                pixels.extend_from_slice(&[c, 255 - c, c / 2, a]);
            }
        }
        for endian in [true, false] {
            for opacity in [0.0, 0.5, 1.0] {
                for len in [4, 60, 64, 68, pixels.len()] {
                    let table = alpha_table(opacity);
                    let mut expected = Vec::new();
                    pack_pixels_scalar(&pixels[..len], &mut expected, &table, endian);
                    let fd = rustix::fs::memfd_create(
                        c"qgsp-test-pixels",
                        rustix::fs::MemfdFlags::CLOEXEC,
                    )
                    .unwrap();
                    let mut file = File::from(fd);
                    write_mapped(&file, &pixels[..len], &table, endian).unwrap();
                    file.seek(SeekFrom::Start(0)).unwrap();
                    let mut actual = Vec::new();
                    file.read_to_end(&mut actual).unwrap();
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
