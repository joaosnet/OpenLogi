//! Whether the agent is starting in a new logon session or continuing one.
//!
//! The mark is a volatile registry key: it disappears at logoff and restart,
//! and survives an agent restart, sleep and hibernate.

#[cfg(target_os = "windows")]
use crate::windows::session as native;

/// Whether this is the first time the agent runs in the current logon session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStart {
    /// The mark was missing: a logon or restart just happened.
    New,
    /// The mark was already there: only the agent restarted.
    Continued,
}

/// Mark the current logon session and say whether the mark was already there.
///
/// Off Windows, or on any error, this answers [`SessionStart::Continued`]: the
/// safe answer, since nothing is unmuted on a continued session.
#[must_use]
pub fn mark_logon_session() -> SessionStart {
    #[cfg(target_os = "windows")]
    {
        native::mark_logon_session().unwrap_or(SessionStart::Continued)
    }
    #[cfg(not(target_os = "windows"))]
    {
        SessionStart::Continued
    }
}
