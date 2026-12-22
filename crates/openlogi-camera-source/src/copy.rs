//! Copies one NV12 frame into a locked Media Foundation buffer, row by row.
//!
//! Pure: the buffer arrives as a slice, so the bounds rules are tested without
//! Media Foundation.

use openlogi_camera_feed::{FRAME_BYTES, HEIGHT, WIDTH};

/// Rows of the Y plane.
const Y_ROWS: usize = HEIGHT as usize;
/// Rows of the interleaved U,V plane, which is half height.
const UV_ROWS: usize = HEIGHT as usize / 2;
/// Bytes of one frame row. Both planes are `WIDTH` bytes wide.
const ROW_BYTES: usize = WIDTH as usize;

/// Writes `frame` into `dst`, whose rows start `pitch` bytes apart.
///
/// The UV plane follows the 720 Y rows, so the 1080 rows of the frame occupy the first
/// `pitch * 1079 + 1280` bytes of `dst`: the last row needs no padding. Nothing is written
/// unless `frame` is exactly [`FRAME_BYTES`], `pitch` is a non-negative stride of at least
/// one row, and `dst` holds all 1080 rows. Returns whether the frame was written.
#[must_use]
pub(crate) fn write_nv12_rows(dst: &mut [u8], pitch: i32, frame: &[u8]) -> bool {
    let Ok(pitch) = usize::try_from(pitch) else {
        return false;
    };
    let total_rows = Y_ROWS + UV_ROWS;
    let Some(needed) = (total_rows - 1)
        .checked_mul(pitch)
        .and_then(|padded| padded.checked_add(ROW_BYTES))
    else {
        return false;
    };
    if frame.len() != FRAME_BYTES || pitch < ROW_BYTES || dst.len() < needed {
        return false;
    }
    let rows = dst.chunks_mut(pitch).take(total_rows);
    for (row_dst, source_row) in rows.zip(frame.as_chunks::<ROW_BYTES>().0) {
        row_dst[..ROW_BYTES].copy_from_slice(source_row);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame whose every byte differs from its neighbours, so a misplaced row shows.
    fn patterned_frame() -> Vec<u8> {
        (0..FRAME_BYTES)
            .map(|index| u8::try_from(index % 251).expect("below 251"))
            .collect()
    }

    /// A destination of `rows` rows at `pitch`, filled with `fill`.
    fn buffer(pitch: usize, rows: usize, fill: u8) -> Vec<u8> {
        vec![fill; pitch * rows]
    }

    #[test]
    fn contiguous_copy_matches_the_frame_exactly() {
        let frame = patterned_frame();
        let mut dst = buffer(ROW_BYTES, 1080, 0);
        assert!(write_nv12_rows(&mut dst, 1280, &frame));
        assert_eq!(dst, frame);
    }

    #[test]
    fn padded_rows_are_written_at_the_pitch_and_padding_is_untouched() {
        let pitch = 1536;
        let frame = patterned_frame();
        let mut dst = buffer(pitch, 1080, 0xEE);
        assert!(write_nv12_rows(&mut dst, 1536, &frame));

        for row in 0..1080 {
            let source = &frame[row * ROW_BYTES..(row + 1) * ROW_BYTES];
            let start = row * pitch;
            assert_eq!(&dst[start..start + ROW_BYTES], source, "row {row}");
            assert!(
                dst[start + ROW_BYTES..start + pitch]
                    .iter()
                    .all(|&byte| byte == 0xEE),
                "padding after row {row}"
            );
        }
    }

    #[test]
    fn uv_plane_starts_after_the_720_luma_rows() {
        let pitch = 1536;
        let frame = patterned_frame();
        let mut dst = buffer(pitch, 1080, 0);
        assert!(write_nv12_rows(&mut dst, 1536, &frame));
        let uv_start = Y_ROWS * ROW_BYTES;
        assert_eq!(
            &dst[Y_ROWS * pitch..Y_ROWS * pitch + ROW_BYTES],
            &frame[uv_start..uv_start + ROW_BYTES]
        );
    }

    #[test]
    fn negative_pitch_is_refused_and_the_buffer_is_left_alone() {
        let frame = patterned_frame();
        let mut dst = buffer(ROW_BYTES, 1080, 7);
        assert!(!write_nv12_rows(&mut dst, -1280, &frame));
        assert!(dst.iter().all(|&byte| byte == 7));
    }

    #[test]
    fn pitch_narrower_than_a_row_is_refused() {
        let frame = patterned_frame();
        let mut dst = buffer(ROW_BYTES, 1080, 7);
        assert!(!write_nv12_rows(&mut dst, 1279, &frame));
        assert!(dst.iter().all(|&byte| byte == 7));
    }

    /// A destination of exactly `pitch * 1079 + ROW_BYTES` bytes, the smallest that fits.
    fn minimal_buffer(pitch: usize, fill: u8) -> Vec<u8> {
        vec![fill; pitch * (1080 - 1) + ROW_BYTES]
    }

    #[test]
    fn buffer_of_exactly_the_minimal_length_is_written_correctly() {
        let pitch = 1536;
        let frame = patterned_frame();
        let mut dst = minimal_buffer(pitch, 0);
        assert!(write_nv12_rows(&mut dst, 1536, &frame));
        let last = 1079 * pitch;
        assert_eq!(&dst[last..last + ROW_BYTES], &frame[1079 * ROW_BYTES..]);
    }

    #[test]
    fn buffer_one_byte_short_of_the_minimal_length_is_refused() {
        let pitch = 1536;
        let frame = patterned_frame();
        let mut dst = minimal_buffer(pitch, 7);
        dst.pop();
        assert!(!write_nv12_rows(&mut dst, 1536, &frame));
        assert!(dst.iter().all(|&byte| byte == 7));
    }

    #[test]
    fn wrong_frame_length_is_refused() {
        let mut dst = buffer(ROW_BYTES, 1080, 7);
        assert!(!write_nv12_rows(
            &mut dst,
            1280,
            &vec![0_u8; FRAME_BYTES - 1]
        ));
        assert!(!write_nv12_rows(&mut dst, 1280, &[]));
        assert!(dst.iter().all(|&byte| byte == 7));
    }

    #[test]
    fn huge_pitch_cannot_overflow_the_size_check() {
        let frame = patterned_frame();
        let mut dst = vec![0; 16];
        assert!(!write_nv12_rows(&mut dst, i32::MAX, &frame));
        assert!(dst.iter().all(|&byte| byte == 0));
    }
}
