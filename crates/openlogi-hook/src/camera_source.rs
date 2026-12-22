//! The OpenLogi camera source: the COM DLL that Windows lists as a camera.
//!
//! Installing and removing it writes under `Program Files` and `HKLM`, so both
//! need administrator rights and only the elevated helper mode calls them.
//! Off Windows, and on Windows builds before 22000, it is never installed.

use std::path::Path;

use crate::system_camera::CameraError;

/// Whether the camera source is installed, and whether this system can use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraSourceState {
    /// This system cannot use the camera source: not Windows, or a build before 22000.
    Unsupported,
    /// The system can use it, but the camera source is not registered.
    NotInstalled,
    /// Registered, and its DLL is present.
    Installed,
}

/// Whether the camera source registered under `clsid` is installed. Reads the
/// registry and checks that the DLL the registration points at exists.
///
/// `clsid` is the registry form with braces, such as
/// `{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64}`. A malformed one reads as not installed.
#[must_use]
pub fn camera_source_state(clsid: &str) -> CameraSourceState {
    #[cfg(target_os = "windows")]
    {
        crate::windows::camera_source::state(clsid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = clsid;
        CameraSourceState::Unsupported
    }
}

/// Copies `dll` into the OpenLogi camera folder under Program Files as
/// `openlogi_camera_source.dll`, then registers it as a camera under `clsid`.
/// Needs administrator rights.
///
/// `clsid` is the registry form with braces, such as
/// `{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64}`.
///
/// # Errors
///
/// Fails off Windows, on builds before 22000, when `clsid` is malformed, when `dll`
/// is not an existing file, or when a copy or a registry write fails.
pub fn install_camera_source(clsid: &str, dll: &Path) -> Result<(), CameraError> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::camera_source::install(clsid, dll)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (clsid, dll);
        Err(CameraError::Unsupported)
    }
}

/// Removes the camera source registered under `clsid`: its registration, its DLL
/// and the OpenLogi folders that are left empty. Needs administrator rights.
/// Anything already missing counts as removed.
///
/// `clsid` is the registry form with braces, such as
/// `{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64}`.
///
/// # Errors
///
/// Fails off Windows, when `clsid` is malformed, or when a registry key or a file
/// cannot be removed.
pub fn remove_camera_source(clsid: &str) -> Result<(), CameraError> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::camera_source::remove(clsid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = clsid;
        Err(CameraError::Unsupported)
    }
}
