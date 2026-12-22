//! Rebuilds frames from the byte chunks read off the pipe.
//!
//! Pure: the chunks come in at whatever size the pipe delivers them, so the
//! header and frame boundaries are tested without a pipe.

use openlogi_camera_feed::{FRAME_BYTES, HEADER_BYTES, Header, Nv12Frame};

/// The bytes on the pipe are not a valid header, so the connection cannot be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutOfStep;

/// Collects headers and frame bodies across chunk boundaries.
pub(crate) struct FrameAssembler {
    /// Bytes of the unit being collected: a header, or a frame body once its header is known.
    pending: Vec<u8>,
    /// The header of the frame whose body is being collected. `None` while a header is expected.
    header: Option<Header>,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAssembler {
    /// An assembler that expects a header first.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            pending: Vec::with_capacity(HEADER_BYTES),
            header: None,
        }
    }

    /// Feeds one chunk read from the pipe and returns every frame it completes, in order.
    ///
    /// At most one header or one frame body is buffered, whatever the chunk size, so the
    /// memory used follows the protocol and not the bytes the pipe sends.
    ///
    /// # Errors
    ///
    /// [`OutOfStep`] when a header does not decode. The caller must drop the connection.
    pub(crate) fn push(&mut self, mut chunk: &[u8]) -> Result<Vec<Nv12Frame>, OutOfStep> {
        let mut frames = Vec::new();
        while !chunk.is_empty() {
            let wanted = self.wanted();
            let take = (wanted - self.pending.len()).min(chunk.len());
            let (now, rest) = chunk.split_at(take);
            self.pending.extend_from_slice(now);
            chunk = rest;
            if self.pending.len() == wanted
                && let Some(frame) = self.complete()?
            {
                frames.push(frame);
            }
        }
        Ok(frames)
    }

    /// How many bytes the unit being collected needs in total.
    fn wanted(&self) -> usize {
        if self.header.is_some() {
            FRAME_BYTES
        } else {
            HEADER_BYTES
        }
    }

    /// Finishes the unit that is now complete: a header, or a whole frame body.
    fn complete(&mut self) -> Result<Option<Nv12Frame>, OutOfStep> {
        if self.header.is_none() {
            let bytes =
                <[u8; HEADER_BYTES]>::try_from(self.pending.as_slice()).map_err(|_| OutOfStep)?;
            let header = Header::decode(&bytes).ok_or(OutOfStep)?;
            self.pending.clear();
            self.pending.reserve_exact(FRAME_BYTES);
            self.header = Some(header);
            return Ok(None);
        }
        self.header = None;
        let body = std::mem::replace(&mut self.pending, Vec::with_capacity(HEADER_BYTES));
        Nv12Frame::new(body).map(Some).ok_or(OutOfStep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_camera_feed::{HEIGHT, WIDTH};

    /// The wire bytes of one frame: its header, then a body filled with `fill`.
    fn wire(sequence: u64, fill: u8) -> Vec<u8> {
        let mut bytes = Header { sequence }.encode().to_vec();
        bytes.extend(std::iter::repeat_n(fill, FRAME_BYTES));
        bytes
    }

    fn filled(fill: u8) -> Nv12Frame {
        Nv12Frame::new(vec![fill; FRAME_BYTES]).expect("a frame of the right size")
    }

    #[test]
    fn one_frame_in_one_chunk() {
        let mut assembler = FrameAssembler::new();
        let frames = assembler.push(&wire(1, 9)).expect("valid stream");
        assert_eq!(frames, vec![filled(9)]);
    }

    #[test]
    fn two_frames_in_one_chunk_come_out_in_order() {
        let mut assembler = FrameAssembler::new();
        let mut chunk = wire(1, 1);
        chunk.extend(wire(2, 2));
        let frames = assembler.push(&chunk).expect("valid stream");
        assert_eq!(frames, vec![filled(1), filled(2)]);
    }

    #[test]
    fn header_split_across_chunks_is_joined() {
        let bytes = wire(3, 5);
        let mut assembler = FrameAssembler::new();
        assert!(assembler.push(&bytes[..10]).expect("valid").is_empty());
        let frames = assembler.push(&bytes[10..]).expect("valid stream");
        assert_eq!(frames, vec![filled(5)]);
    }

    #[test]
    fn frame_body_split_across_many_chunks_is_joined() {
        let bytes = wire(4, 6);
        let mut assembler = FrameAssembler::new();
        let mut frames = Vec::new();
        for chunk in bytes.chunks(1000) {
            frames.extend(assembler.push(chunk).expect("valid stream"));
        }
        assert_eq!(frames, vec![filled(6)]);
    }

    #[test]
    fn one_byte_at_a_time_yields_both_frames() {
        let mut bytes = wire(1, 3);
        bytes.extend(wire(2, 4));
        let mut assembler = FrameAssembler::new();
        let mut frames = Vec::new();
        for byte in &bytes {
            frames.extend(
                assembler
                    .push(std::slice::from_ref(byte))
                    .expect("valid stream"),
            );
        }
        assert_eq!(frames, vec![filled(3), filled(4)]);
    }

    #[test]
    fn empty_chunk_changes_nothing() {
        let mut assembler = FrameAssembler::new();
        assert!(assembler.push(&[]).expect("valid").is_empty());
        let frames = assembler.push(&wire(1, 8)).expect("valid stream");
        assert_eq!(frames, vec![filled(8)]);
    }

    #[test]
    fn bad_magic_is_out_of_step() {
        let mut bytes = wire(1, 0);
        bytes[0] = b'X';
        let mut assembler = FrameAssembler::new();
        assert_eq!(assembler.push(&bytes), Err(OutOfStep));
    }

    #[test]
    fn wrong_size_in_header_is_out_of_step() {
        let mut bytes = wire(1, 0);
        bytes[8..12].copy_from_slice(&(WIDTH + 1).to_le_bytes());
        let mut assembler = FrameAssembler::new();
        assert_eq!(assembler.push(&bytes), Err(OutOfStep));

        let mut bytes = wire(1, 0);
        bytes[12..16].copy_from_slice(&(HEIGHT - 1).to_le_bytes());
        let mut assembler = FrameAssembler::new();
        assert_eq!(assembler.push(&bytes), Err(OutOfStep));
    }

    #[test]
    fn bad_header_is_refused_even_when_split() {
        let mut bytes = wire(1, 0);
        bytes[5] = 9;
        let mut assembler = FrameAssembler::new();
        assert!(
            assembler
                .push(&bytes[..3])
                .expect("still a partial header")
                .is_empty()
        );
        assert_eq!(assembler.push(&bytes[3..]), Err(OutOfStep));
    }
}
