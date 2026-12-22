//! Cameras: the physical cameras Windows knows about, whether each one is
//! switched off, and the one-time permission that lets the agent switch them.
//!
//! A camera here is a physical device of setup class Camera. Software cameras
//! (instance ids starting with `SWD\`) are never listed, permitted or switched.
//!
//! Off Windows there are no cameras, no permission, and switching is refused.

use std::collections::BTreeSet;

use thiserror::Error;

#[cfg(target_os = "windows")]
use crate::windows::{account, camera_devices, camera_tasks};

/// Whether Windows lets apps use a camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraPower {
    /// Apps can use the camera.
    On,
    /// The camera is disabled; no app can use it.
    Off,
}

/// Whether a camera is plugged in and usable right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraConnection {
    /// Present; `power` is whether Windows lets apps use it.
    Connected {
        /// The camera's power state.
        power: CameraPower,
    },
    /// Known to the system but not plugged in.
    Disconnected,
}

/// One physical camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemCamera {
    /// The device instance id, stable across restarts.
    pub id: String,
    /// The friendly name, or the instance id when Windows gives no name.
    pub name: String,
    /// Whether the camera is connected, and its power state.
    pub connection: CameraConnection,
}

/// Which cameras the current user may switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraPermission {
    /// The [`camera_key`] of every camera whose two switch tasks this user, and
    /// nobody else but administrators, may start.
    pub cameras: BTreeSet<String>,
}

impl CameraPermission {
    /// Whether the user may switch `instance_id`.
    #[must_use]
    pub fn covers(&self, instance_id: &str) -> bool {
        self.cameras.contains(&camera_key(instance_id))
    }

    /// Whether the user may switch any camera.
    #[must_use]
    pub fn is_given(&self) -> bool {
        !self.cameras.is_empty()
    }
}

/// Why a camera could not be switched or permitted.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum CameraError {
    /// Camera control only exists on Windows.
    #[error("camera control is only available on Windows")]
    Unsupported,
    /// The switch tasks of this camera are not registered yet.
    #[error("the camera switch is not allowed yet")]
    NotAllowed,
    /// The id is not a physical camera of this PC.
    #[error("not a physical camera of this PC")]
    InvalidCamera,
    /// The account the permission is for is not a user of this PC.
    #[error("not a user account of this PC")]
    InvalidAccount,
    /// The administrator did not confirm the account the permission is for.
    #[error("the account was not confirmed")]
    AccountNotConfirmed,
    /// A Windows call failed.
    #[error("the Windows camera call failed: {0}")]
    Os(String),
    /// Windows refused a change to the switch tasks. Each entry is one failure.
    #[error("{}", .0.join("; "))]
    TaskFailures(Vec<String>),
}

/// Every physical camera connected now. Empty off Windows or on failure.
#[must_use]
pub fn system_cameras() -> Vec<SystemCamera> {
    #[cfg(target_os = "windows")]
    {
        camera_devices::cameras()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// The cameras the current user may switch. Empty off Windows.
///
/// # Errors
///
/// Fails when Windows cannot say which switch tasks exist or who may start them,
/// which is not the same as having none.
pub fn camera_permission() -> Result<CameraPermission, CameraError> {
    #[cfg(target_os = "windows")]
    {
        camera_tasks::permission()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(CameraPermission::default())
    }
}

/// Starts the switch task of one camera, turning it on or off. It does not wait
/// for the device to change.
///
/// # Errors
///
/// Fails off Windows, when `instance_id` is not a physical camera, or when its
/// switch tasks are not registered for the current user.
pub fn request_camera_power(instance_id: &str, power: CameraPower) -> Result<(), CameraError> {
    #[cfg(target_os = "windows")]
    {
        camera_tasks::request(instance_id, power)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (instance_id, power);
        Err(CameraError::Unsupported)
    }
}

/// The user this process runs as, in the form [`allow_camera_switching`] takes.
/// Read it in the process of the person who asks: an elevated helper may run as
/// another administrator. `None` off Windows or when Windows cannot say.
#[must_use]
pub fn camera_account() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        account::current_account_sid()
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Registers the switch tasks of each listed camera, which only the user `account`
/// (from [`camera_account`]) and administrators can then start. Needs administrator
/// rights; ids that are not connected physical cameras are skipped. When the process
/// runs as someone else, it first asks on screen whether `account` is the right one.
/// A camera has one permitted user: allowing it for another replaces the first. Tasks
/// that are not limited to one user, as an earlier version registered them, are deleted
/// for every camera, connected or not.
///
/// # Errors
///
/// Fails off Windows, when `account` is not a user or is not confirmed, or when
/// Windows refuses to delete such an earlier task, to register a task or to limit it to
/// `account`. The other tasks that existed before are then put back; one that cannot be
/// is part of the error.
pub fn allow_camera_switching(cameras: &[String], account: &str) -> Result<(), CameraError> {
    #[cfg(target_os = "windows")]
    {
        camera_tasks::allow(cameras, account)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (cameras, account);
        Err(CameraError::Unsupported)
    }
}

/// Deletes every switch task under `\OpenLogi\Camera\`. Needs administrator
/// rights. A missing folder counts as success.
///
/// # Errors
///
/// Fails off Windows, or when Windows cannot list the tasks or refuses to delete one.
pub fn remove_camera_switching() -> Result<(), CameraError> {
    #[cfg(target_os = "windows")]
    {
        camera_tasks::remove()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(CameraError::Unsupported)
    }
}

/// The name part of a camera's switch tasks: the 64-bit FNV-1a hash of the
/// instance id converted to ASCII uppercase, as 16 lowercase hex digits.
#[must_use]
pub fn camera_key(instance_id: &str) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let hash = instance_id
        .bytes()
        .map(|byte| byte.to_ascii_uppercase())
        .fold(OFFSET_BASIS, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(PRIME)
        });
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_key_of_the_empty_id_is_the_offset_basis() {
        assert_eq!(camera_key(""), "cbf29ce484222325");
    }

    #[test]
    fn camera_key_ignores_letter_case() {
        assert_eq!(
            camera_key("USB\\VID_0BDA&PID_5522"),
            camera_key("usb\\vid_0bda&pid_5522")
        );
        assert_eq!(camera_key("a"), camera_key("A"));
    }

    #[test]
    fn camera_key_is_sixteen_lowercase_hex_digits() {
        let key = camera_key("USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000");
        assert_eq!(key.len(), 16);
        assert!(
            key.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );
    }

    #[test]
    fn permission_covers_only_registered_cameras() {
        let id = "USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000";
        let mut permission = CameraPermission::default();
        assert!(!permission.is_given());
        assert!(!permission.covers(id));
        permission.cameras.insert(camera_key(id));
        assert!(permission.is_given());
        assert!(permission.covers(&id.to_lowercase()));
        assert!(!permission.covers("USB\\VID_0000&PID_0000\\1"));
    }
}
