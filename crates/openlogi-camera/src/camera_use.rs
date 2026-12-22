//! Which programs are taking pictures from a camera right now, reported each time
//! that changes.
//!
//! Windows sees every program that uses a camera through Media Foundation's frame
//! server, even for one photo. Software cameras that work only through DirectShow
//! never reach the frame server, so their users are not reported.

use std::path::PathBuf;

use thiserror::Error;

/// Why camera use cannot be watched.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CameraUseError {
    /// This platform does not report who uses a camera.
    #[error("camera use is not reported on this platform")]
    Unsupported,
    /// Windows or Media Foundation refused the request.
    #[error("Windows refused to report camera use: {0}")]
    Os(String),
}

/// One program taking pictures from one camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraUser {
    /// The camera's device path, which stays the same between reports.
    pub camera_id: String,
    /// The camera's name as Windows shows it.
    pub camera: String,
    /// The program's process id.
    pub process_id: u32,
    /// The program's executable, or `None` when it closed before it could be read.
    pub program: Option<PathBuf>,
}

/// Reports camera use for as long as this value lives. Dropping it stops the
/// reports and waits for one in progress.
pub struct CameraUseMonitor {
    /// Kept alive for the monitor's lifetime; dropping it stops the reports.
    #[cfg(target_os = "windows")]
    _worker: crate::camera_use_windows::Worker,
}

/// Calls `report` with everyone using a camera each time that changes.
///
/// Every call carries the full list, so a program that is missing from it has
/// stopped. The first calls come at once; the very first can be empty even while a
/// camera is in use, and nothing is reported when this fails. A program that only lists or opens a camera, without taking a
/// picture, is not reported. `report` runs on a thread Windows owns.
///
/// # Errors
///
/// [`CameraUseError::Unsupported`] off Windows and [`CameraUseError::Os`] when
/// Windows refuses.
pub fn watch_camera_use(
    report: impl Fn(Vec<CameraUser>) + Send + Sync + 'static,
) -> Result<CameraUseMonitor, CameraUseError> {
    #[cfg(target_os = "windows")]
    {
        crate::camera_use_windows::start(Box::new(report))
            .map(|worker| CameraUseMonitor { _worker: worker })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = report;
        Err(CameraUseError::Unsupported)
    }
}
