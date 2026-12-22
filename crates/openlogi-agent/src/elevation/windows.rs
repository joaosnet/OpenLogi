//! Windows elevation: the agent's own token, and the shell launch that starts
//! the GUI without it.

#![expect(
    unsafe_code,
    reason = "the process token and its handle are win32 FFI with no safe wrapper in windows-sys"
)]

use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;

use tracing::warn;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenElevationType};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::tray_windows;

/// `TOKEN_ELEVATION_TYPE` for the full token an administrator holds once UAC
/// has granted it. The default (1) and limited (3) tokens are not elevated.
const ELEVATION_TYPE_FULL: u32 = 2;

/// Whether this process holds the full administrator token.
pub(super) fn is_elevated() -> bool {
    match elevation_type() {
        Some(value) => elevation_from_raw(value),
        None => false,
    }
}

/// Maps a raw `TOKEN_ELEVATION_TYPE` to "runs elevated".
fn elevation_from_raw(value: u32) -> bool {
    value == ELEVATION_TYPE_FULL
}

/// The `TOKEN_ELEVATION_TYPE` of this process, or `None` when the token
/// cannot be read.
fn elevation_type() -> Option<u32> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle from GetCurrentProcess needs no closing, and
    // `token` is a valid out-pointer for the call.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if opened == 0 {
        warn!("could not open the agent's process token — assuming not elevated");
        return None;
    }
    let mut value: u32 = 0;
    let mut returned: u32 = 0;
    let length = u32::try_from(size_of::<u32>()).unwrap_or(0);
    // SAFETY: `token` is the handle opened above; the buffer is a `u32` and
    // its size is passed as `length`.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenElevationType,
            (&raw mut value).cast::<c_void>(),
            length,
            &raw mut returned,
        )
    };
    // SAFETY: `token` came from OpenProcessToken and is closed exactly once.
    unsafe {
        CloseHandle(token);
    }
    if read == 0 {
        warn!("could not read the agent's elevation type — assuming not elevated");
        return None;
    }
    Some(value)
}

/// Close the GUI and return the command that starts it unelevated. The GUI
/// is probed before anything is closed, so a missing binary leaves it
/// running. Once the GUI is gone, the tray icon is removed and the overlay
/// helper is asked to leave, so neither lingers past the restart.
pub(super) fn prepare_unelevated_restart() -> Option<Command> {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            warn!(%error, "could not resolve the agent's own path — cannot restart without administrator rights");
            return None;
        }
    };
    let dir = exe.parent()?;
    let Some(gui) = tray_windows::gui_executable(dir) else {
        warn!(dir = %dir.display(), "no GUI binary found next to the agent — staying elevated");
        return None;
    };
    tray_windows::terminate_guis();
    tray_windows::remove_icon();
    crate::overlay::evict_on_quit();
    let system_root = std::env::var_os("SystemRoot");
    Some(launcher_command(system_root.as_deref(), &gui))
}

/// The command that opens `gui` through the shell. Explorer is the user's
/// own shell and is not elevated, so the GUI it starts runs unelevated.
fn launcher_command(system_root: Option<&OsStr>, gui: &Path) -> Command {
    let program: PathBuf = match system_root {
        Some(root) => Path::new(root).join("explorer.exe"),
        None => PathBuf::from("explorer.exe"),
    };
    let mut command = Command::new(program);
    command.arg(gui);
    command
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::{elevation_from_raw, elevation_type, launcher_command};

    #[test]
    fn the_current_process_reports_an_elevation_type() {
        assert!(elevation_type().is_some());
    }

    #[test]
    fn only_the_full_token_counts_as_elevated() {
        assert!(!elevation_from_raw(1), "default token is not elevated");
        assert!(elevation_from_raw(2), "full token is elevated");
        assert!(!elevation_from_raw(3), "limited token is not elevated");
        assert!(!elevation_from_raw(0), "unknown value is not elevated");
        assert!(!elevation_from_raw(7), "unknown value is not elevated");
    }

    #[test]
    fn launcher_runs_explorer_from_system_root() {
        let command = launcher_command(
            Some(OsStr::new(r"C:\Windows")),
            Path::new(r"C:\Apps\OpenLogi.exe"),
        );
        assert_eq!(
            command.get_program(),
            Path::new(r"C:\Windows").join("explorer.exe").as_os_str()
        );
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(args, [OsStr::new(r"C:\Apps\OpenLogi.exe")]);
    }

    #[test]
    fn launcher_falls_back_to_explorer_on_path_without_system_root() {
        let command = launcher_command(None, Path::new(r"C:\Apps\OpenLogi.exe"));
        assert_eq!(command.get_program(), OsStr::new("explorer.exe"));
    }
}
