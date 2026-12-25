//! The size of an image, read from its header without decoding it.
//!
//! A file's size on disk says little about its size in memory: an 80 megapixel
//! blank PNG is about 230 kB, and the model server decodes it to 240 MB. So the
//! size the header claims is checked before the file goes anywhere.
//!
//! The walk is strict. A second size header is refused rather than ignored,
//! because decoders disagree on which one counts (Pillow takes the last), and a
//! check that reads the other one can be walked past.

use thiserror::Error;

use crate::media::MediaType;

/// Room for an A4 page at 600 dpi (4,960 × 7,016, about 35 megapixels).
pub const MAX_PIXELS: u64 = 40_000_000;
/// Longest side, so a long thin strip can't pass on its pixel count alone.
pub const MAX_SIDE: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImageSizeError {
    #[error("the image header is damaged, so its size can't be checked")]
    Unreadable,
    #[error(
        "the image is {width} x {height} pixels; the limit is {} megapixels and {MAX_SIDE} pixels a side",
        MAX_PIXELS / 1_000_000
    )]
    TooLarge { width: u32, height: u32 },
}

/// Checks a PNG or JPEG is small enough to decode. PDFs have no size of their
/// own until a page is rendered, so they pass.
pub fn check_image_size(media_type: MediaType, bytes: &[u8]) -> Result<(), ImageSizeError> {
    let size = match media_type {
        MediaType::Png => png_size(bytes),
        MediaType::Jpeg => jpeg_size(bytes),
        MediaType::Pdf => return Ok(()),
    };
    let (width, height) = size
        .filter(|(width, height)| *width > 0 && *height > 0)
        .ok_or(ImageSizeError::Unreadable)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS || width.max(height) > MAX_SIDE {
        return Err(ImageSizeError::TooLarge { width, height });
    }
    Ok(())
}

/// Walks the chunks up to the first image data. `None` unless there is exactly
/// one `IHDR`, and it comes first.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: usize = 8;
    const CHECKSUM: usize = 4;
    let mut rest = bytes.get(SIGNATURE..)?;
    let mut size = None;
    loop {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let (name, after) = after.split_first_chunk::<4>()?;
        if name == b"IDAT" {
            return size;
        }
        let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
        let data = after.get(..length)?;
        if (name == b"IHDR") != size.is_none() {
            return None;
        }
        if name == b"IHDR" {
            let (width, data) = data.split_first_chunk::<4>()?;
            let (height, _) = data.split_first_chunk::<4>()?;
            size = Some((u32::from_be_bytes(*width), u32::from_be_bytes(*height)));
        }
        rest = after.get(length.checked_add(CHECKSUM)?..)?;
    }
}

/// Walks the segments up to the first scan. `None` unless there is exactly one
/// frame header.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const START_OF_IMAGE: usize = 2;
    let mut rest = bytes.get(START_OF_IMAGE..)?;
    let mut size = None;
    loop {
        rest = rest.strip_prefix(&[0xFF])?;
        // Any number of 0xFF fill bytes may come before the marker code.
        while let Some(after) = rest.strip_prefix(&[0xFF]) {
            rest = after;
        }
        let (code, after) = rest.split_first()?;
        if *code == 0xDA {
            return size;
        }
        // The length counts its own two bytes.
        let (length, _) = after.split_first_chunk::<2>()?;
        let length = usize::from(u16::from_be_bytes(*length));
        let data = after.get(2..length)?;
        // Every start-of-frame code: C0 to CF, apart from Huffman tables (C4),
        // a reserved code (C8) and arithmetic coding settings (CC).
        if matches!(code, 0xC0..=0xCF) && !matches!(code, 0xC4 | 0xC8 | 0xCC) {
            let [_, h1, h0, w1, w0, ..] = *data else {
                return None;
            };
            let frame = (
                u32::from(u16::from_be_bytes([w1, w0])),
                u32::from(u16::from_be_bytes([h1, h0])),
            );
            if size.replace(frame).is_some() {
                return None;
            }
        }
        rest = after.get(length..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(name: &[u8], data: &[u8]) -> Vec<u8> {
        let length = u32::try_from(data.len()).unwrap().to_be_bytes();
        [&length[..], name, data, b"crc."].concat()
    }

    fn ihdr(width: u32, height: u32) -> Vec<u8> {
        let size = [width.to_be_bytes(), height.to_be_bytes()].concat();
        chunk(b"IHDR", &[&size[..], &[8, 2, 0, 0, 0]].concat())
    }

    fn png(chunks: &[Vec<u8>]) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n".to_vec(), chunks.concat()].concat()
    }

    fn segment(code: u8, data: &[u8]) -> Vec<u8> {
        let length = u16::try_from(data.len() + 2).unwrap().to_be_bytes();
        [&[0xFF, code][..], &length, data].concat()
    }

    fn frame(code: u8, width: u16, height: u16) -> Vec<u8> {
        let (w, h) = (width.to_be_bytes(), height.to_be_bytes());
        segment(code, &[8, h[0], h[1], w[0], w[1], 1, 1, 0x11, 0])
    }

    fn jpeg(segments: &[Vec<u8>]) -> Vec<u8> {
        [vec![0xFF, 0xD8], segments.concat(), segment(0xDA, &[0; 6])].concat()
    }

    fn check_png(chunks: &[Vec<u8>]) -> Result<(), ImageSizeError> {
        check_image_size(MediaType::Png, &png(chunks))
    }

    fn check_jpeg(segments: &[Vec<u8>]) -> Result<(), ImageSizeError> {
        check_image_size(MediaType::Jpeg, &jpeg(segments))
    }

    #[test]
    fn ordinary_scans_pass() {
        let data = chunk(b"IDAT", b"");
        // A4 at 600 dpi, with other chunks around the header's own.
        assert_eq!(
            check_png(&[ihdr(4960, 7016), chunk(b"tEXt", b"x"), data]),
            Ok(())
        );
        // Baseline and progressive, after an application segment and tables.
        for code in [0xC0, 0xC2] {
            let segments = [
                segment(0xE0, b"JFIF"),
                segment(0xC4, &[0; 20]),
                frame(code, 2480, 3508),
            ];
            assert_eq!(check_jpeg(&segments), Ok(()));
        }
    }

    #[test]
    fn images_that_decode_too_large_are_refused() {
        let too_large = |width, height| Err(ImageSizeError::TooLarge { width, height });
        let data = chunk(b"IDAT", b"");
        assert_eq!(
            check_png(&[ihdr(10_000, 8000), data.clone()]),
            too_large(10_000, 8000)
        );
        assert_eq!(check_png(&[ihdr(10, 50_000), data]), too_large(10, 50_000));
        assert_eq!(
            check_jpeg(&[frame(0xC2, 65_535, 65_535)]),
            too_large(65_535, 65_535)
        );
    }

    #[test]
    fn a_second_size_header_is_refused() {
        let data = chunk(b"IDAT", b"");
        let unreadable = Err(ImageSizeError::Unreadable);
        assert_eq!(
            check_png(&[ihdr(10, 10), ihdr(50_000, 50_000), data]),
            unreadable
        );
        assert_eq!(
            check_jpeg(&[frame(0xC0, 10, 10), frame(0xC0, 50_000, 50_000)]),
            unreadable
        );
    }

    #[test]
    fn damaged_headers_are_refused_without_a_panic() {
        let whole = [
            (
                MediaType::Png,
                png(&[ihdr(10, 10), chunk(b"IDAT", b"")]),
                // Up to and including the name of the data chunk.
                8 + 25 + 8,
            ),
            (MediaType::Jpeg, jpeg(&[frame(0xC0, 10, 10)]), 2 + 13 + 2),
        ];
        for (media_type, bytes, enough) in whole {
            for end in 0..=bytes.len() {
                let result = check_image_size(media_type, &bytes[..end]);
                assert_eq!(result.is_ok(), end >= enough, "{media_type:?} cut at {end}");
            }
        }
        assert!(check_png(&[ihdr(0, 10), chunk(b"IDAT", b"")]).is_err());
        // A height of 0 means "defined later", which can't be checked here.
        assert!(check_jpeg(&[frame(0xC0, 10, 0)]).is_err());
        // A segment that claims to be shorter than its own length field.
        assert!(check_jpeg(&[vec![0xFF, 0xE0, 0, 0]]).is_err());
    }
}
