//! Whether a frame is a whole picture and whether it was taken in the dark.

use std::panic;

use thiserror::Error;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

const SIGNATURE: [u8; 3] = [0xFF, 0xD8, 0xFF];
const END: [u8; 2] = [0xFF, 0xD9];
/// The frames of today have 1280×720. Decoding takes a few times three bytes per pixel.
const MAX_WIDTH: u16 = 3840;
const MAX_HEIGHT: u16 = 2160;
/// By infrared light the camera takes frames without any colour at all. A snowy day has
/// little of it: of 56 real frames the greyest one had 1.2 % of such pixels.
const GREY_TOLERANCE: u8 = 4;
const COLOUR_SHARE: f64 = 0.001;

#[derive(Debug, PartialEq, Eq, Error)]
pub enum JpegError {
    #[error("the frame is not a JPEG")]
    Signature,
    #[error("the frame has {width}x{height} pixels, more than {MAX_WIDTH}x{MAX_HEIGHT}")]
    TooLarge { width: u16, height: u16 },
    #[error("the frame is not a baseline JPEG")]
    Kind,
    #[error("the frame has unknown colours")]
    Colours,
    #[error("the frame has no end")]
    NoEnd,
    #[error("the frame is damaged: {0}")]
    Damaged(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub width: u16,
    pub height: u16,
    /// Without colours, as the camera sees by infrared light.
    pub is_night: bool,
}

/// Decodes the whole frame, but only after its size in the header is allowed.
pub fn examine(bytes: &[u8]) -> Result<Picture, JpegError> {
    if !bytes.starts_with(&SIGNATURE) {
        return Err(JpegError::Signature);
    }
    // An error in the decoder must not end the thread.
    panic::catch_unwind(|| decode(bytes))
        .unwrap_or_else(|_| Err(JpegError::Damaged("the decoder has failed".into())))
}

fn decode(bytes: &[u8]) -> Result<Picture, JpegError> {
    let damaged = |error: &dyn ToString| JpegError::Damaged(error.to_string());
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(u16::MAX.into())
        .set_max_height(u16::MAX.into());
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|error| damaged(&error))?;
    let info = decoder.info().ok_or_else(|| damaged(&"no header"))?;
    let (width, height) = (info.width, info.height);
    if width > MAX_WIDTH || height > MAX_HEIGHT {
        return Err(JpegError::TooLarge { width, height });
    }
    // The first passes of a progressive picture look whole when the others are lost. The
    // default is baseline, the decoder does not export the names of the kinds.
    if info.sof != Default::default() {
        return Err(JpegError::Kind);
    }
    let colours = decoder.input_colorspace().ok_or(JpegError::Colours)?;
    if !matches!(colours, ColorSpace::Luma | ColorSpace::YCbCr) {
        return Err(JpegError::Colours);
    }
    decoder.set_options(options.jpeg_set_out_colorspace(colours));
    let pixels = decoder.decode().map_err(|error| damaged(&error))?;
    // The decoder forgives an absent end. The camera may add zeros after it.
    let last = bytes.iter().rposition(|&byte| byte != 0);
    if !last.is_some_and(|last| bytes[..=last].ends_with(&END)) {
        return Err(JpegError::NoEnd);
    }
    Ok(Picture {
        width,
        height,
        is_night: colours == ColorSpace::Luma || is_grey(pixels.as_chunks().0),
    })
}

/// Of the brightness and two colours of every pixel.
fn is_grey(pixels: &[[u8; 3]]) -> bool {
    let is_coloured = |[_, blue, red]: &&[u8; 3]| {
        blue.abs_diff(128) > GREY_TOLERANCE || red.abs_diff(128) > GREY_TOLERANCE
    };
    let coloured = pixels.iter().filter(is_coloured).count();
    coloured as f64 <= pixels.len() as f64 * COLOUR_SHARE
}

#[cfg(test)]
mod tests {
    use super::super::tests::{DAY, GRAY, NIGHT, PROGRESSIVE};
    use super::*;

    /// Position of the height in the header, the width follows it.
    fn size_at(bytes: &[u8]) -> usize {
        let is_start = |pair: &[u8]| pair == [0xFF, 0xC0];
        bytes.windows(2).position(is_start).unwrap() + 5
    }

    #[test]
    fn night_is_told_from_day_by_the_colours() {
        for (bytes, is_night) in [(DAY, false), (NIGHT, true), (GRAY, true)] {
            let picture = Picture {
                width: 64,
                height: 48,
                is_night,
            };
            assert_eq!(examine(bytes), Ok(picture));
        }
    }

    #[test]
    fn a_little_colour_is_enough_for_a_day() {
        // Traces of the compression are no colours.
        let mut pixels = vec![[90, 124, 132]; 10_000];
        assert!(is_grey(&pixels));
        pixels[..10].fill([90, 128, 133]);
        assert!(is_grey(&pixels));
        pixels[10] = [90, 123, 128];
        assert!(!is_grey(&pixels));
    }

    #[test]
    fn cut_frame_is_refused_wherever_it_is_cut() {
        for whole in [DAY, NIGHT, GRAY] {
            for length in 0..whole.len() {
                assert!(examine(&whole[..length]).is_err(), "{length}");
                // An end that somebody has added does not help before the last bytes.
                if length + 16 < whole.len() {
                    let closed = [&whole[..length], &END].concat();
                    assert!(examine(&closed).is_err(), "{length} closed");
                }
            }
            assert!(examine(&[whole, &[0; 7]].concat()).is_ok());
            assert_eq!(examine(&[whole, b"more"].concat()), Err(JpegError::NoEnd));
        }
    }

    #[test]
    fn huge_size_is_refused_by_the_header() {
        let mut bytes = DAY.to_vec();
        let at = size_at(&bytes);
        assert_eq!(bytes[at..at + 4], [0, 48, 0, 64]);
        bytes[at..at + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        // Nothing of the picture is left, so it was not decoded.
        let scan = bytes.windows(2).position(|pair| pair == [0xFF, 0xDA]);
        bytes.truncate(scan.unwrap() + 14);
        let (width, height) = (u16::MAX, u16::MAX);
        assert_eq!(examine(&bytes), Err(JpegError::TooLarge { width, height }));
        for (height, width) in [(2161, 64), (48, 3841)] {
            bytes[at..at + 2].copy_from_slice(&u16::to_be_bytes(height));
            bytes[at + 2..at + 4].copy_from_slice(&u16::to_be_bytes(width));
            assert_eq!(examine(&bytes), Err(JpegError::TooLarge { width, height }));
        }
    }

    #[test]
    fn other_files_and_spoiled_headers_are_refused() {
        for bytes in [&b""[..], b"<html>", b"\x89PNG\r\n\x1a\n", b"\xFF\xD8"] {
            assert_eq!(examine(bytes), Err(JpegError::Signature));
        }
        assert_eq!(examine(PROGRESSIVE), Err(JpegError::Kind));
        let mut bytes = DAY.to_vec();
        let at = size_at(&bytes);
        bytes[at..at + 2].fill(0);
        assert!(matches!(examine(&bytes), Err(JpegError::Damaged(_))));
        // Whatever is spoiled, the thread goes on.
        for whole in [DAY, PROGRESSIVE] {
            for at in 3..whole.len() {
                for spoiled in [0x00, 0xFF, whole[at] ^ 0x55] {
                    let mut bytes = whole.to_vec();
                    bytes[at] = spoiled;
                    let _ = examine(&bytes);
                }
            }
        }
    }
}
