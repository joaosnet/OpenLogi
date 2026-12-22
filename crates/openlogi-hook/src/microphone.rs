//! Microphones: the audio capture endpoints the operating system knows about,
//! and each one's system mute state.
//!
//! Off Windows the list is empty and setting a mute is refused.

use thiserror::Error;

#[cfg(target_os = "windows")]
use crate::windows::microphone as native;

/// Whether a microphone lets sound through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuteState {
    /// The system mute is on.
    Muted,
    /// The system mute is off.
    Live,
}

/// Whether a microphone is plugged in and usable right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicrophoneConnection {
    /// Usable; `mute` is its current system mute state.
    Connected {
        /// The endpoint's system mute state.
        mute: MuteState,
    },
    /// Known to the system but not plugged in.
    Disconnected,
}

/// One audio capture endpoint of the operating system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    /// The endpoint id string, stable across restarts.
    pub id: String,
    /// The friendly name, e.g. "Microphone (Realtek Audio)".
    pub name: String,
    /// Whether the endpoint is connected, and if so its mute state.
    pub connection: MicrophoneConnection,
    /// Whether this is the default capture device for the console or the
    /// communications role.
    pub system_default: bool,
}

/// Why a microphone could not be changed.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum MicrophoneError {
    /// Microphone control only exists on Windows.
    #[error("microphone control is only available on Windows")]
    Unsupported,
    /// No capture endpoint with this id is connected.
    #[error("no connected microphone with id {0}")]
    UnknownMicrophone(String),
    /// A Windows audio call failed.
    #[error("the Windows audio call failed: {0}")]
    Os(String),
}

/// Every capture endpoint, connected ones first. Empty off Windows or on failure.
#[must_use]
pub fn microphones() -> Vec<Microphone> {
    #[cfg(target_os = "windows")]
    {
        native::microphones()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// Set one endpoint's system mute.
///
/// # Errors
///
/// Fails off Windows, when no connected endpoint has `id`, or when Windows
/// refuses the change.
pub fn set_microphone_mute(id: &str, state: MuteState) -> Result<(), MicrophoneError> {
    #[cfg(target_os = "windows")]
    {
        native::set_microphone_mute(id, state)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (id, state);
        Err(MicrophoneError::Unsupported)
    }
}
