//! Bounded CPU snapshots of Wayland shared-memory buffers.
//!
//! Read through the fd instead of borrowing a client-owned mapping. An
//! unexpected truncate is then a read error, not a fault in the compositor.

use std::{fs::File, io, os::unix::fs::FileExt};

const MAX_EDGE: usize = 8192;
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShmPixelFormat {
    Argb8888,
    Xrgb8888,
}

#[derive(Clone, Copy, Debug)]
pub struct ShmBufferLayout {
    pub offset: i32,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: ShmPixelFormat,
}

#[derive(Debug, Eq, PartialEq)]
pub struct CpuSurfacePixels {
    pub width: u32,
    pub height: u32,
    /// Tightly packed, premultiplied BGRA, independent of the client's stride.
    pub bgra: Vec<u8>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl ShmBufferLayout {
    /// Copy an SHM buffer into compositor-owned storage. The geometry is
    /// validated against both the declared pool and the currently backed range.
    pub fn snapshot(self, file: &File, pool_len: u64) -> io::Result<CpuSurfacePixels> {
        let offset = u64::try_from(self.offset).map_err(|_| invalid("negative buffer offset"))?;
        let width = usize::try_from(self.width).map_err(|_| invalid("negative width"))?;
        let height = usize::try_from(self.height).map_err(|_| invalid("negative height"))?;
        if width == 0 || height == 0 || width > MAX_EDGE || height > MAX_EDGE {
            return Err(invalid("unsupported buffer dimensions"));
        }
        let stride = usize::try_from(self.stride).map_err(|_| invalid("negative stride"))?;
        let row_bytes = width * 4;
        if stride < row_bytes || stride % 4 != 0 {
            return Err(invalid("invalid stride for a 32-bit buffer"));
        }
        let byte_count = row_bytes * height;
        if byte_count > MAX_FRAME_BYTES {
            return Err(invalid("buffer exceeds the CPU snapshot limit"));
        }
        let end = offset + (height as u64 - 1) * stride as u64 + row_bytes as u64;
        let metadata = file.metadata()?;
        if !metadata.is_file() || end > pool_len || end > metadata.len() {
            return Err(invalid("buffer extends beyond its backing pool"));
        }
        let mut bgra = vec![0; byte_count];
        if stride == row_bytes {
            file.read_exact_at(&mut bgra, offset)?;
        } else {
            for (row, pixels) in bgra.chunks_exact_mut(row_bytes).enumerate() {
                file.read_exact_at(pixels, offset + row as u64 * stride as u64)?;
            }
        }
        // Native-endian ARGB words have the desired BGRA layout on LE hosts.
        #[cfg(target_endian = "big")]
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.reverse();
        }
        if self.format == ShmPixelFormat::Xrgb8888 {
            for alpha in bgra.iter_mut().skip(3).step_by(4) {
                *alpha = 255;
            }
        }
        Ok(CpuSurfacePixels {
            width: width as u32,
            height: height as u32,
            bgra,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn backing(words: &[u32]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        for word in words {
            file.write_all(&word.to_ne_bytes()).unwrap();
        }
        file
    }

    fn padded_layout(format: ShmPixelFormat) -> ShmBufferLayout {
        ShmBufferLayout {
            offset: 4,
            width: 1,
            height: 2,
            stride: 8,
            format,
        }
    }

    #[test]
    fn client_pixels_copy_offset_and_skip_padding() {
        let file = backing(&[0xdead_beef, 0x8040_2010, 0xdead_beef, 0x2010_0804]);
        let frame = padded_layout(ShmPixelFormat::Argb8888)
            .snapshot(&file, 16)
            .unwrap();
        assert_eq!((frame.width, frame.height), (1, 2));
        assert_eq!(frame.bgra, [0x10, 0x20, 0x40, 0x80, 4, 8, 0x10, 0x20]);
    }

    #[test]
    fn client_pixels_force_opaque_xrgb_and_reject_short_backing() {
        let file = backing(&[0, 0x0012_3456, 0, 0x0065_4321]);
        let layout = padded_layout(ShmPixelFormat::Xrgb8888);
        assert!(layout.snapshot(&file, 15).is_err());
        assert_eq!(
            layout.snapshot(&file, 16).unwrap().bgra,
            [0x56, 0x34, 0x12, 255, 0x21, 0x43, 0x65, 255]
        );
        file.set_len(12).unwrap();
        assert!(layout.snapshot(&file, 16).is_err());
    }

    #[test]
    fn client_pixels_reject_bad_dimensions_offset_and_stride() {
        let file = backing(&[0; 8]);
        let base = padded_layout(ShmPixelFormat::Argb8888);
        for layout in [
            ShmBufferLayout { width: 0, ..base },
            ShmBufferLayout {
                height: i32::MAX,
                ..base
            },
            ShmBufferLayout { stride: 3, ..base },
            ShmBufferLayout { offset: -1, ..base },
        ] {
            assert!(layout.snapshot(&file, 32).is_err());
        }
    }
}
