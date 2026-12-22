//! Administrator rights: whether this agent runs elevated, and the relaunch
//! that drops them. Only Windows has elevation, so everywhere else the agent
//! is never elevated and there is nothing to restart.

#[cfg(target_os = "windows")]
mod windows;

/// Whether this agent process runs with administrator rights.
#[cfg(target_os = "windows")]
pub(crate) fn is_elevated() -> bool {
    windows::is_elevated()
}

/// Whether this agent process runs with administrator rights. Elevation does
/// not exist off Windows.
#[cfg(not(target_os = "windows"))]
pub(crate) fn is_elevated() -> bool {
    false
}

/// Close the running GUI and return the command that starts it again at the
/// user's own level. `None` when the restart cannot be done; the agent then
/// stays up, still elevated.
#[cfg(target_os = "windows")]
pub(crate) fn prepare_unelevated_restart() -> Option<std::process::Command> {
    windows::prepare_unelevated_restart()
}

/// Off Windows there is no elevated agent to restart.
#[cfg(not(target_os = "windows"))]
pub(crate) fn prepare_unelevated_restart() -> Option<std::process::Command> {
    None
}
