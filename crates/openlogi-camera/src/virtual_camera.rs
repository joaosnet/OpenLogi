//! A virtual camera: a software camera source that Windows lists beside the real
//! webcams, registered for as long as the [`VirtualCamera`] value lives.
//!
//! The camera's frames come from the OpenLogi camera source DLL, which Windows
//! loads when an application opens the camera. This module only registers it.

use thiserror::Error;

/// The `HRESULT` Media Foundation returns when the camera source's class is not
/// registered: the source is not installed, or its registration is gone.
pub(crate) const CLASS_NOT_REGISTERED: u32 = 0x8004_0154;

/// Why a virtual camera could not be created.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum VirtualCameraError {
    /// This platform has no virtual camera.
    #[error("virtual cameras are not supported on this platform")]
    Unsupported,
    /// The camera source is not registered with Windows.
    #[error("the OpenLogi camera source is not installed")]
    NotInstalled,
    /// Windows or Media Foundation refused the request.
    #[error("Windows refused the virtual camera: {0}")]
    Os(String),
}

/// A virtual camera registered with Windows for as long as this value lives.
/// Dropping it removes the camera again.
pub struct VirtualCamera {
    /// Kept alive for the camera's lifetime; dropping it removes the camera.
    #[cfg(target_os = "windows")]
    _worker: crate::virtual_camera_windows::Worker,
}

/// Registers a virtual camera named `friendly_name`, backed by the camera source
/// registered under the class id `clsid`.
///
/// Windows may add its own words after the name; that is expected.
///
/// # Errors
///
/// [`VirtualCameraError::Unsupported`] off Windows,
/// [`VirtualCameraError::NotInstalled`] when the camera source's class is not
/// registered, and [`VirtualCameraError::Os`] for any other refusal.
pub fn create_virtual_camera(
    friendly_name: &str,
    clsid: &str,
) -> Result<VirtualCamera, VirtualCameraError> {
    #[cfg(target_os = "windows")]
    {
        crate::virtual_camera_windows::start(friendly_name, clsid)
            .map(|worker| VirtualCamera { _worker: worker })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (friendly_name, clsid);
        Err(VirtualCameraError::Unsupported)
    }
}

/// Maps a failed `HRESULT` from camera creation to an error.
#[cfg(any(test, target_os = "windows"))]
#[must_use]
pub(crate) fn classify_hresult(code: i32) -> VirtualCameraError {
    if code.cast_unsigned() == CLASS_NOT_REGISTERED {
        VirtualCameraError::NotInstalled
    } else {
        VirtualCameraError::Os(format!("HRESULT {code:#010x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::{VirtualCameraError, classify_hresult};

    #[test]
    fn an_unregistered_class_means_the_source_is_not_installed() {
        assert_eq!(
            classify_hresult(0x8004_0154_u32.cast_signed()),
            VirtualCameraError::NotInstalled
        );
    }

    #[test]
    fn any_other_failure_is_an_os_error_with_the_code() {
        let error = classify_hresult(0x8000_4005_u32.cast_signed());
        assert_eq!(
            error,
            VirtualCameraError::Os("HRESULT 0x80004005".to_owned())
        );
    }

    #[test]
    fn the_messages_read_well() {
        assert_eq!(
            VirtualCameraError::NotInstalled.to_string(),
            "the OpenLogi camera source is not installed"
        );
    }
}
