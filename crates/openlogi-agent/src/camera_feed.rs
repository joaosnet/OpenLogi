//! The live camera feed the virtual camera reads: the feed thread, and the
//! Windows pieces that supply frames to `openlogi-agent-core`'s
//! `VirtualCameraFeed` (see `camera_feed/windows.rs`).

mod windows;

pub(crate) use windows::{FileImages, PipeSink, SystemFrameSource};

use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_agent_core::virtual_camera::{Pace, VirtualCameraFeed};
use tracing::warn;

/// How long the feed thread sleeps between ticks while nobody watches.
const IDLE_PERIOD: Duration = Duration::from_millis(250);
/// How long the feed thread sleeps between ticks while a viewer is served.
const LIVE_PERIOD: Duration = Duration::from_millis(33);

/// The capture id `openlogi_camera::start_stream` takes for a camera's instance
/// id: `\\?\` followed by the instance id with every `\` replaced by `#`.
///
/// `start_stream` matches only the part before `#{` against the Media Foundation
/// symbolic links, ignoring case, so this is enough to select the camera.
pub(crate) fn capture_id_for_instance(instance_id: &str) -> String {
    format!(r"\\?\{}", instance_id.replace('\\', "#"))
}

/// Start the `openlogi-camera-feed` thread, which ticks the feed forever.
///
/// Returns at once; a thread that cannot start is logged and the feed stays idle.
pub(crate) fn spawn(feed: Arc<VirtualCameraFeed>) {
    let spawned = std::thread::Builder::new()
        .name("openlogi-camera-feed".to_owned())
        .spawn(move || run(&feed));
    if let Err(error) = spawned {
        warn!(%error, "could not start the virtual camera feed thread");
    }
}

fn run(feed: &VirtualCameraFeed) {
    loop {
        let period = match feed.tick(Instant::now()) {
            Pace::Idle => IDLE_PERIOD,
            Pace::Live => LIVE_PERIOD,
        };
        std::thread::sleep(period);
    }
}

#[cfg(test)]
mod tests {
    use super::capture_id_for_instance;

    #[test]
    fn the_instance_id_becomes_a_capture_id_with_hashes() {
        assert_eq!(
            capture_id_for_instance(r"USB\VID_0BDA&PID_5522&MI_00\6&19F9F46E&0&0000"),
            r"\\?\USB#VID_0BDA&PID_5522&MI_00#6&19F9F46E&0&0000"
        );
    }

    #[test]
    fn an_id_without_backslashes_only_gets_the_prefix() {
        assert_eq!(capture_id_for_instance("abc&def"), r"\\?\abc&def");
    }

    #[test]
    fn an_empty_id_gives_just_the_prefix() {
        assert_eq!(capture_id_for_instance(""), r"\\?\");
    }
}
