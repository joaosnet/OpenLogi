//! Pure picture logic for the virtual camera: BGRA pictures become NV12 frames,
//! the chosen placeholder image is decoded, and the placeholder frame is picked.
//!
//! Nothing here touches the operating system.

use std::io::Cursor;

use image::ImageDecoder;
use openlogi_camera_feed::{HEIGHT, Nv12Frame, WIDTH};
use openlogi_core::config::{
    CameraPlaceholder, ImageFit, PlaceholderFallback, VirtualCameraSettings,
};

/// Luma of the black level in limited range.
const BLACK_Y: u8 = 16;
/// Chroma of no colour.
const NEUTRAL_CHROMA: u8 = 128;
/// Widest and tallest a chosen picture may be, in pixels.
const MAX_SIDE: u32 = 8192;
/// Most memory a chosen picture may need while it decodes.
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

/// A tightly packed BGRA picture: `width * height * 4` bytes, row-major, blue
/// first in each four-byte pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgra {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The pixel bytes.
    pub pixels: Vec<u8>,
}

impl Bgra {
    /// Wraps `pixels` when both sides are non-zero and the length is exactly
    /// `width * height * 4`.
    #[must_use]
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        (pixels.len() == expected).then_some(Self {
            width,
            height,
            pixels,
        })
    }
}

/// Converts a picture to one 1280x720 NV12 frame.
///
/// `Fill` scales the picture to cover the frame and crops the centre; `Whole`
/// scales it to fit inside and leaves black bars. Sampling is nearest
/// neighbour. Colour is BT.601 limited range; chroma comes from the top-left
/// pixel of each 2x2 block. A picture already 1280x720 is copied without
/// scaling.
#[must_use]
pub fn to_nv12(picture: &Bgra, fit: ImageFit) -> Nv12Frame {
    let mut bytes = black_bytes();
    let width = picture.width as usize;
    let height = picture.height as usize;
    if width == 0 || height == 0 {
        return black();
    }
    if picture.width == WIDTH && picture.height == HEIGHT {
        let frame_width = WIDTH as usize;
        write_frame(&mut bytes, picture, |x, y| Some((y * frame_width + x) * 4));
    } else {
        let (scaled_width, scaled_height) = scaled_size(width, height, fit);
        write_frame(&mut bytes, picture, |x, y| {
            let sx = source_coordinate(x, scaled_width, WIDTH as usize, fit)?;
            let sy = source_coordinate(y, scaled_height, HEIGHT as usize, fit)?;
            let px = sx * width / scaled_width;
            let py = sy * height / scaled_height;
            Some((py * width + px) * 4)
        });
    }
    Nv12Frame::new(bytes).unwrap_or_else(black)
}

/// Decodes a PNG or JPEG file and turns it upright by its EXIF orientation.
/// `None` for anything else, and for pictures over the size limits.
#[must_use]
pub fn decode_image(bytes: &[u8]) -> Option<Bgra> {
    let orientation = orientation_of(bytes);
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(decode_limits());
    let mut picture = reader.decode().ok()?;
    picture.apply_orientation(orientation);
    let picture = picture.into_rgba8();
    let (width, height) = picture.dimensions();
    let mut pixels = picture.into_raw();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Bgra::new(width, height, pixels)
}

/// The EXIF orientation of a picture, or no transform when it has none or cannot be read.
fn orientation_of(bytes: &[u8]) -> image::metadata::Orientation {
    let Ok(mut reader) = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() else {
        return image::metadata::Orientation::NoTransforms;
    };
    reader.limits(decode_limits());
    reader
        .into_decoder()
        .ok()
        .and_then(|mut decoder| decoder.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms)
}

/// The most a chosen picture may be: its sides and the memory it may need.
fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits
}

/// The frame to send while the real camera is not providing pictures.
///
/// `Black` is always black. `Image` is the chosen image, or black when there is
/// none. `LastFrame` is the last frame sent, or when there is none the fallback
/// applies (`Black` or the chosen image).
#[must_use]
pub fn placeholder(
    settings: &VirtualCameraSettings,
    last: Option<&Nv12Frame>,
    image: Option<&Nv12Frame>,
) -> Nv12Frame {
    match settings.placeholder {
        CameraPlaceholder::Black => black(),
        CameraPlaceholder::Image => image_or_black(image),
        CameraPlaceholder::LastFrame => match last {
            Some(frame) => frame.clone(),
            None => match settings.fallback {
                PlaceholderFallback::Black => black(),
                PlaceholderFallback::Image => image_or_black(image),
            },
        },
    }
}

/// The black frame: Y 16, U and V 128.
fn black() -> Nv12Frame {
    Nv12Frame::black()
}

fn image_or_black(image: Option<&Nv12Frame>) -> Nv12Frame {
    image.map_or_else(black, Clone::clone)
}

/// The bytes of a black NV12 frame.
fn black_bytes() -> Vec<u8> {
    let luma = WIDTH as usize * HEIGHT as usize;
    let mut bytes = vec![BLACK_Y; luma];
    bytes.resize(luma * 3 / 2, NEUTRAL_CHROMA);
    bytes
}

/// Size of the scaled picture before it is placed in the frame. For `Fill` it
/// covers the frame (at least one side equals the frame); for `Whole` it fits
/// inside it.
fn scaled_size(width: usize, height: usize, fit: ImageFit) -> (usize, usize) {
    let frame_width = WIDTH as usize;
    let frame_height = HEIGHT as usize;
    let taller_frame = width.saturating_mul(frame_height) >= frame_width.saturating_mul(height);
    let fitting = width.saturating_mul(frame_height) <= frame_width.saturating_mul(height);
    match fit {
        ImageFit::Fill if taller_frame => (
            (width * frame_height / height).max(frame_width),
            frame_height,
        ),
        ImageFit::Fill => (
            frame_width,
            (height * frame_width / width).max(frame_height),
        ),
        ImageFit::Whole if fitting => (
            (width * frame_height / height).clamp(1, frame_width),
            frame_height,
        ),
        ImageFit::Whole => (
            frame_width,
            (height * frame_width / width).clamp(1, frame_height),
        ),
    }
}

/// The scaled picture's coordinate under frame coordinate `dst` on one axis,
/// or `None` where the frame shows black. `Fill` crops the scaled picture
/// evenly from both sides; `Whole` centres it with black around it.
fn source_coordinate(dst: usize, scaled: usize, frame: usize, fit: ImageFit) -> Option<usize> {
    match fit {
        ImageFit::Fill => Some(dst + scaled.saturating_sub(frame) / 2),
        ImageFit::Whole => dst
            .checked_sub(frame.saturating_sub(scaled) / 2)
            .filter(|s| *s < scaled),
    }
}

/// Writes the frame's Y plane and interleaved UV plane. `sample` maps a frame
/// pixel to the byte offset of its source pixel; pixels it does not map keep
/// their black value.
fn write_frame(bytes: &mut [u8], picture: &Bgra, sample: impl Fn(usize, usize) -> Option<usize>) {
    let frame_width = WIDTH as usize;
    let frame_height = HEIGHT as usize;
    let chroma_start = frame_width * frame_height;
    for y in 0..frame_height {
        for x in 0..frame_width {
            let Some(offset) = sample(x, y) else {
                continue;
            };
            let Some(px) = picture.pixels.get(offset..offset + 4) else {
                continue;
            };
            let (b, g, r) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            put(bytes, y * frame_width + x, luma(r, g, b));
            if x % 2 == 0 && y % 2 == 0 {
                let uv = chroma_start + (y / 2) * frame_width + x;
                put(bytes, uv, chroma_u(r, g, b));
                put(bytes, uv + 1, chroma_v(r, g, b));
            }
        }
    }
}

fn put(bytes: &mut [u8], index: usize, value: u8) {
    if let Some(slot) = bytes.get_mut(index) {
        *slot = value;
    }
}

fn to_byte(value: i32) -> u8 {
    u8::try_from(value.clamp(0, 255)).unwrap_or(u8::MAX)
}

/// BT.601 limited-range luma.
fn luma(r: i32, g: i32, b: i32) -> u8 {
    to_byte(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16)
}

/// BT.601 limited-range U (Cb).
fn chroma_u(r: i32, g: i32, b: i32) -> u8 {
    to_byte(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128)
}

/// BT.601 limited-range V (Cr).
fn chroma_v(r: i32, g: i32, b: i32) -> u8 {
    to_byte(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use openlogi_camera_feed::{FRAME_BYTES, HEIGHT, Nv12Frame, WIDTH};
    use openlogi_core::config::{
        CameraPlaceholder, ImageFit, PlaceholderFallback, VirtualCameraSettings,
    };

    use super::{Bgra, decode_image, placeholder, to_nv12};

    const WHITE: [u8; 3] = [255, 255, 255];
    const RED: [u8; 3] = [0, 0, 255];
    const BLACK: [u8; 3] = [0, 0, 0];

    /// A solid picture; `bgr` is blue, green, red.
    fn solid(width: u32, height: u32, bgr: [u8; 3]) -> Bgra {
        let [b, g, r] = bgr;
        let count = width as usize * height as usize;
        Bgra {
            width,
            height,
            pixels: [b, g, r, 255].repeat(count),
        }
    }

    fn frame_width() -> usize {
        WIDTH as usize
    }

    fn luma_at(frame: &Nv12Frame, x: usize, y: usize) -> u8 {
        frame.as_bytes()[y * frame_width() + x]
    }

    /// (U, V) of the 2x2 block containing `(x, y)`.
    fn chroma_at(frame: &Nv12Frame, x: usize, y: usize) -> (u8, u8) {
        let base = frame_width() * HEIGHT as usize + (y / 2) * frame_width() + (x / 2) * 2;
        (frame.as_bytes()[base], frame.as_bytes()[base + 1])
    }

    fn all_luma(frame: &Nv12Frame) -> Vec<u8> {
        frame.as_bytes()[..frame_width() * HEIGHT as usize].to_vec()
    }

    fn settings(
        placeholder: CameraPlaceholder,
        fallback: PlaceholderFallback,
    ) -> VirtualCameraSettings {
        VirtualCameraSettings {
            placeholder,
            fallback,
            ..VirtualCameraSettings::default()
        }
    }

    #[test]
    fn new_checks_size_and_length() {
        assert!(Bgra::new(0, 4, Vec::new()).is_none());
        assert!(Bgra::new(4, 0, Vec::new()).is_none());
        assert!(Bgra::new(2, 2, vec![0; 15]).is_none());
        assert!(Bgra::new(2, 2, vec![0; 16]).is_some());
    }

    #[test]
    fn white_1280x720_is_copied_without_scaling() {
        let frame = to_nv12(&solid(1280, 720, WHITE), ImageFit::Fill);
        assert_eq!(frame.as_bytes().len(), FRAME_BYTES);
        assert!(all_luma(&frame).iter().all(|y| *y == 235));
        assert_eq!(chroma_at(&frame, 0, 0), (128, 128));
        assert_eq!(chroma_at(&frame, 1278, 718), (128, 128));
    }

    #[test]
    fn black_1280x720_has_black_levels() {
        let frame = to_nv12(&solid(1280, 720, BLACK), ImageFit::Fill);
        assert!(all_luma(&frame).iter().all(|y| *y == 16));
        assert_eq!(chroma_at(&frame, 0, 0), (128, 128));
    }

    #[test]
    fn red_1280x720_has_expected_yuv() {
        let frame = to_nv12(&solid(1280, 720, RED), ImageFit::Fill);
        assert!(all_luma(&frame).iter().all(|y| *y == 82));
        assert_eq!(chroma_at(&frame, 0, 0), (90, 240));
        assert_eq!(chroma_at(&frame, 1278, 718), (90, 240));
    }

    #[test]
    fn a_640x360_picture_fills_the_frame() {
        let frame = to_nv12(&solid(640, 360, RED), ImageFit::Fill);
        assert!(all_luma(&frame).iter().all(|y| *y == 82));
        let whole = to_nv12(&solid(640, 360, RED), ImageFit::Whole);
        assert!(all_luma(&whole).iter().all(|y| *y == 82));
    }

    #[test]
    fn whole_fit_leaves_black_bars_left_and_right() {
        let frame = to_nv12(&solid(100, 100, RED), ImageFit::Whole);
        assert_eq!(luma_at(&frame, 0, 360), 16);
        assert_eq!(luma_at(&frame, 279, 360), 16);
        assert_eq!(luma_at(&frame, 280, 360), 82);
        assert_eq!(luma_at(&frame, 640, 360), 82);
        assert_eq!(luma_at(&frame, 999, 360), 82);
        assert_eq!(luma_at(&frame, 1000, 360), 16);
        assert_eq!(luma_at(&frame, 1279, 360), 16);
    }

    #[test]
    fn fill_fit_covers_the_whole_frame() {
        let frame = to_nv12(&solid(100, 100, RED), ImageFit::Fill);
        assert!(all_luma(&frame).iter().all(|y| *y == 82));
        assert_eq!(luma_at(&frame, 0, 0), 82);
        assert_eq!(luma_at(&frame, 1279, 719), 82);
    }

    #[test]
    fn decodes_a_png() {
        let picture = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])
            .expect("a 2x1 RGBA buffer");
        let mut encoded = Cursor::new(Vec::new());
        picture
            .write_to(&mut encoded, image::ImageFormat::Png)
            .expect("encodes a PNG");
        let decoded = decode_image(&encoded.into_inner()).expect("decodes");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.pixels, vec![0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn decodes_a_jpeg() {
        let picture =
            image::RgbImage::from_raw(8, 8, [255, 0, 0].repeat(64)).expect("an 8x8 RGB buffer");
        let mut encoded = Cursor::new(Vec::new());
        picture
            .write_to(&mut encoded, image::ImageFormat::Jpeg)
            .expect("encodes a JPEG");
        let decoded = decode_image(&encoded.into_inner()).expect("decodes");
        assert_eq!((decoded.width, decoded.height), (8, 8));
    }

    #[test]
    fn garbage_does_not_decode() {
        assert!(decode_image(b"definitely not a picture").is_none());
        assert!(decode_image(&[]).is_none());
    }

    #[test]
    fn a_picture_wider_than_the_limit_is_refused() {
        let picture = image::RgbaImage::new(8193, 1);
        let mut encoded = Cursor::new(Vec::new());
        picture
            .write_to(&mut encoded, image::ImageFormat::Png)
            .expect("encodes a PNG");
        assert!(decode_image(&encoded.into_inner()).is_none());
    }

    /// A 16x8 JPEG with an EXIF orientation tag, inserted right after the start marker.
    fn jpeg_with_orientation(orientation: u16) -> Vec<u8> {
        let picture =
            image::RgbImage::from_raw(16, 8, [255, 0, 0].repeat(128)).expect("a 16x8 RGB buffer");
        let mut encoded = Cursor::new(Vec::new());
        picture
            .write_to(&mut encoded, image::ImageFormat::Jpeg)
            .expect("encodes a JPEG");
        let jpeg = encoded.into_inner();
        // A big-endian TIFF header with one IFD entry: tag 0x0112 (orientation), SHORT.
        let mut payload = b"Exif\0\0MM\0*".to_vec();
        payload.extend_from_slice(&8u32.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&0x0112u16.to_be_bytes());
        payload.extend_from_slice(&3u16.to_be_bytes());
        payload.extend_from_slice(&1u32.to_be_bytes());
        payload.extend_from_slice(&orientation.to_be_bytes());
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(&0u32.to_be_bytes());
        let length = u16::try_from(payload.len() + 2).expect("a short segment");
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn a_photo_turned_by_its_exif_orientation_is_upright() {
        let turned = decode_image(&jpeg_with_orientation(6)).expect("decodes");
        assert_eq!((turned.width, turned.height), (8, 16));
        let plain = decode_image(&jpeg_with_orientation(1)).expect("decodes");
        assert_eq!((plain.width, plain.height), (16, 8));
    }

    /// A picture of four quadrants of different colour: top left, top right,
    /// bottom left, bottom right. `colours` are blue, green, red per quadrant.
    fn quadrants(width: u32, height: u32, colours: [[u8; 3]; 4]) -> Bgra {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let quadrant = usize::from(y >= height / 2) * 2 + usize::from(x >= width / 2);
                let [blue, green, red] = colours[quadrant];
                pixels.extend_from_slice(&[blue, green, red, 255]);
            }
        }
        Bgra {
            width,
            height,
            pixels,
        }
    }

    const BLUE: [u8; 3] = [255, 0, 0];
    /// Black, white, red and blue, in quadrant order.
    const QUADRANTS: [[u8; 3]; 4] = [BLACK, WHITE, RED, BLUE];

    /// Checks each quadrant's colour (luma and chroma) at its centre point.
    fn assert_quadrants_at(frame: &Nv12Frame, centres: [(usize, usize); 4]) {
        for (colour, (x, y)) in QUADRANTS.iter().zip(centres) {
            let expected = to_nv12(&solid(1280, 720, *colour), ImageFit::Fill);
            assert_eq!(
                luma_at(frame, x, y),
                luma_at(&expected, 0, 0),
                "luma at ({x}, {y})"
            );
            assert_eq!(
                chroma_at(frame, x, y),
                chroma_at(&expected, 0, 0),
                "chroma at ({x}, {y})"
            );
        }
    }

    #[test]
    fn a_1280x720_picture_keeps_its_quadrants_in_place() {
        let frame = to_nv12(&quadrants(1280, 720, QUADRANTS), ImageFit::Fill);
        assert_quadrants_at(&frame, [(320, 180), (960, 180), (320, 540), (960, 540)]);
    }

    #[test]
    fn a_scaled_fill_keeps_its_quadrants_in_place() {
        let frame = to_nv12(&quadrants(640, 360, QUADRANTS), ImageFit::Fill);
        assert_quadrants_at(&frame, [(320, 180), (960, 180), (320, 540), (960, 540)]);
    }

    #[test]
    fn a_square_whole_fit_is_centred_between_black_bands() {
        let frame = to_nv12(&quadrants(100, 100, QUADRANTS), ImageFit::Whole);
        assert_eq!(luma_at(&frame, 0, 360), 16);
        assert_eq!(luma_at(&frame, 279, 360), 16);
        assert_eq!(luma_at(&frame, 1000, 360), 16);
        assert_eq!(luma_at(&frame, 1279, 360), 16);
        assert_quadrants_at(&frame, [(460, 180), (820, 180), (460, 540), (820, 540)]);
    }

    #[test]
    fn placeholder_table() {
        let red = to_nv12(&solid(1280, 720, RED), ImageFit::Fill);
        let white = to_nv12(&solid(1280, 720, WHITE), ImageFit::Fill);
        let black = Nv12Frame::black();

        let black_mode = settings(CameraPlaceholder::Black, PlaceholderFallback::Image);
        assert_eq!(placeholder(&black_mode, Some(&red), Some(&white)), black);

        let image_mode = settings(CameraPlaceholder::Image, PlaceholderFallback::Black);
        assert_eq!(placeholder(&image_mode, Some(&red), Some(&white)), white);
        assert_eq!(placeholder(&image_mode, Some(&red), None), black);

        let last_with_frame = settings(CameraPlaceholder::LastFrame, PlaceholderFallback::Image);
        assert_eq!(placeholder(&last_with_frame, Some(&red), Some(&white)), red);

        let last_black_fallback =
            settings(CameraPlaceholder::LastFrame, PlaceholderFallback::Black);
        assert_eq!(placeholder(&last_black_fallback, None, Some(&white)), black);

        let last_image_fallback =
            settings(CameraPlaceholder::LastFrame, PlaceholderFallback::Image);
        assert_eq!(placeholder(&last_image_fallback, None, Some(&white)), white);
        assert_eq!(placeholder(&last_image_fallback, None, None), black);
    }
}
