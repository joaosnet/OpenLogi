//! Running a program as administrator. Only Windows has the `runas` verb; the
//! other systems refuse.

use std::path::Path;

use thiserror::Error;

#[cfg(target_os = "windows")]
use crate::windows::elevate as native;

/// How an elevated run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevatedRun {
    /// The program ran and exited with `exit_code`.
    Finished {
        /// The program's exit code.
        exit_code: u32,
    },
    /// The user refused the administrator confirmation.
    Declined,
}

/// Why a program could not be run as administrator.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ElevateError {
    /// Elevation only exists on Windows.
    #[error("running as administrator is only available on Windows")]
    Unsupported,
    /// A Windows call failed.
    #[error("the Windows elevation call failed: {0}")]
    Os(String),
}

/// Runs `program` with `arguments` as administrator (one Windows confirmation)
/// and waits for it. It blocks: call it off the UI thread.
///
/// # Errors
///
/// Fails off Windows, or when Windows cannot start the program.
pub fn run_elevated(program: &Path, arguments: &[String]) -> Result<ElevatedRun, ElevateError> {
    #[cfg(target_os = "windows")]
    {
        native::run_elevated(program, arguments)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (program, arguments);
        Err(ElevateError::Unsupported)
    }
}
