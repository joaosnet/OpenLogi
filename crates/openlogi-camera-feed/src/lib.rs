//! The wire protocol between the OpenLogi agent and the OpenLogi Camera source.
//!
//! The agent serves frames over a named pipe; the camera source reads them.
//! Every frame is one [`Header`] followed by one [`Nv12Frame`]. Nothing here
//! touches the operating system, so both sides can compile and test it anywhere.

/// Frame width in pixels. Fixed for the whole feed.
pub const WIDTH: u32 = 1280;
/// Frame height in pixels. Fixed for the whole feed.
pub const HEIGHT: u32 = 720;
/// Bytes in one NV12 frame: a full Y plane, then interleaved U,V at half size.
pub const FRAME_BYTES: usize = 1_382_400;
/// Frames per second the feed is offered at.
pub const FRAMES_PER_SECOND: u32 = 30;
/// The pipe the agent serves and the camera source reads.
pub const PIPE_NAME: &str = r"\\.\pipe\openlogi-camera-feed";
/// COM class id of the camera source, registry form.
pub const SOURCE_CLSID: &str = "{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64}";
/// The same class id as [`SOURCE_CLSID`], as a 128-bit value.
pub const SOURCE_CLSID_VALUE: u128 = 0x7B1E_3C52_9A4F_4D6B_8E21_5C0A_9F3D_7E64;
/// Bytes in one [`Header`] on the pipe.
pub const HEADER_BYTES: usize = 24;

/// The four magic bytes at the start of every header.
const MAGIC: [u8; 4] = *b"OLCF";
/// The protocol version a header must carry.
const VERSION: u32 = 1;
/// Y sample of black in limited range.
const BLACK_Y: u8 = 16;
/// Chroma sample of black (neutral) in limited range.
const BLACK_CHROMA: u8 = 128;
/// Bytes of the Y plane, one per pixel.
const Y_BYTES: usize = (WIDTH as usize) * (HEIGHT as usize);

/// One NV12 frame of exactly [`FRAME_BYTES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nv12Frame(Box<[u8]>);

impl Nv12Frame {
    /// Wraps `bytes` as a frame. `None` unless it is exactly [`FRAME_BYTES`] long.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (bytes.len() == FRAME_BYTES).then(|| Self(bytes.into_boxed_slice()))
    }

    /// A frame of black: Y = 16, U = V = 128.
    #[must_use]
    pub fn black() -> Self {
        let mut bytes = vec![BLACK_CHROMA; FRAME_BYTES];
        bytes[..Y_BYTES].fill(BLACK_Y);
        Self(bytes.into_boxed_slice())
    }

    /// The frame's bytes: the Y plane, then the interleaved U,V plane.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The header written before each frame on the pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Counts up by one for every frame the agent sends.
    pub sequence: u64,
}

impl Header {
    /// The header's bytes, little-endian.
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut out = [0u8; HEADER_BYTES];
        out[0..4].copy_from_slice(&MAGIC);
        out[4..8].copy_from_slice(&VERSION.to_le_bytes());
        out[8..12].copy_from_slice(&WIDTH.to_le_bytes());
        out[12..16].copy_from_slice(&HEIGHT.to_le_bytes());
        out[16..24].copy_from_slice(&self.sequence.to_le_bytes());
        out
    }

    /// Reads a header. `None` for a wrong magic, version, width or height.
    #[must_use]
    pub fn decode(bytes: &[u8; HEADER_BYTES]) -> Option<Self> {
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let width = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let height = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if bytes[0..4] != MAGIC || version != VERSION || width != WIDTH || height != HEIGHT {
            return None;
        }
        let sequence = u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        Some(Self { sequence })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header() -> Header {
        Header {
            sequence: 0x0102_0304_0506_0708,
        }
    }

    #[test]
    fn header_round_trips() {
        let bytes = sample_header().encode();
        assert_eq!(&bytes[0..4], b"OLCF");
        assert_eq!(Header::decode(&bytes), Some(sample_header()));
    }

    #[test]
    fn header_layout_is_little_endian() {
        let bytes = sample_header().encode();
        assert_eq!(bytes[4..8], 1u32.to_le_bytes());
        assert_eq!(bytes[8..12], WIDTH.to_le_bytes());
        assert_eq!(bytes[12..16], HEIGHT.to_le_bytes());
        assert_eq!(bytes[16..24], 0x0102_0304_0506_0708u64.to_le_bytes());
    }

    #[test]
    fn decode_refuses_each_wrong_field() {
        let good = sample_header().encode();
        let corrupt = |at: usize, value: u8| {
            let mut bytes = good;
            bytes[at] = value;
            bytes
        };
        assert_eq!(Header::decode(&corrupt(0, b'X')), None, "magic");
        assert_eq!(Header::decode(&corrupt(4, 2)), None, "version");
        assert_eq!(Header::decode(&corrupt(8, 1)), None, "width");
        assert_eq!(Header::decode(&corrupt(12, 1)), None, "height");
    }

    #[test]
    fn sequence_is_not_checked_by_decode() {
        let mut bytes = sample_header().encode();
        bytes[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Header::decode(&bytes), Some(Header { sequence: u64::MAX }));
    }

    #[test]
    fn black_frame_has_limited_range_black_planes() {
        let frame = Nv12Frame::black();
        let bytes = frame.as_bytes();
        assert_eq!(bytes.len(), FRAME_BYTES);
        assert!(bytes[..Y_BYTES].iter().all(|&y| y == 16));
        assert!(bytes[Y_BYTES..].iter().all(|&c| c == 128));
    }

    #[test]
    fn frame_constructor_checks_the_length() {
        assert!(Nv12Frame::new(vec![0; FRAME_BYTES]).is_some());
        assert!(Nv12Frame::new(vec![0; FRAME_BYTES - 1]).is_none());
        assert!(Nv12Frame::new(vec![0; FRAME_BYTES + 1]).is_none());
        assert!(Nv12Frame::new(Vec::new()).is_none());
    }

    #[test]
    fn frame_size_matches_the_format() {
        assert_eq!(FRAME_BYTES, Y_BYTES * 3 / 2);
    }

    #[test]
    fn source_clsid_strings_describe_the_same_guid() {
        let hex: String = SOURCE_CLSID
            .chars()
            .filter(char::is_ascii_hexdigit)
            .collect();
        assert_eq!(hex.len(), 32);
        let parsed = u128::from_str_radix(&hex, 16).expect("hex digits");
        assert_eq!(parsed, SOURCE_CLSID_VALUE);
    }
}
