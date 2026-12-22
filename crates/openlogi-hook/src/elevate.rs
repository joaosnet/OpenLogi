//! Running a program as administrator. Only Windows has the `runas` verb; the
//! other systems refuse.

use std::path::{Path, PathBuf};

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

/// The file name of the camera report, inside the OpenLogi folder.
const CAMERA_REPORT_NAME: &str = "camera-permission.log";

/// The result file of an elevated camera-permission run:
/// `<Program Files>\OpenLogi\camera-permission.log`. Program Files is writable by
/// administrators only, so a standard user cannot pre-create or link the file.
/// `None` off Windows, or when Program Files cannot be found.
#[must_use]
pub fn camera_report_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::camera_source::program_files()
            .ok()
            .map(|program_files| camera_report_file_in(&program_files))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// The report file inside the given Program Files folder. Pure, so the path can be
/// checked without touching the real Program Files.
#[must_use]
pub fn camera_report_file_in(program_files: &Path) -> PathBuf {
    program_files.join("OpenLogi").join(CAMERA_REPORT_NAME)
}

/// The report text for `lines`: one line per failure, each ending in a newline.
/// Line breaks inside a failure become spaces, so one failure is one line.
fn report_text(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.replace(['\r', '\n'], " "));
        text.push('\n');
    }
    text
}

/// Replaces the camera report with `lines`, one failure per line. No lines removes
/// the report: a success leaves no file. Does nothing off Windows.
///
/// # Errors
///
/// Fails when the file cannot be written or removed.
pub fn write_camera_report(lines: &[String]) -> std::io::Result<()> {
    let Some(path) = camera_report_path() else {
        return Ok(());
    };
    if lines.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, report_text(lines))
}

/// The lines of the last camera report, or none when it is missing or unreadable.
#[must_use]
pub fn read_camera_report() -> Vec<String> {
    let Some(path) = camera_report_path() else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_file_is_named_inside_the_openlogi_folder() {
        assert_eq!(
            camera_report_file_in(Path::new(r"D:\Apps")),
            PathBuf::from(r"D:\Apps\OpenLogi\camera-permission.log")
        );
    }

    #[test]
    fn one_failure_is_one_line_of_the_report() {
        let lines = [
            "allow\ttasks\tfirst\r\nsecond".to_owned(),
            "allow\trollback\tthird".to_owned(),
        ];
        assert_eq!(
            report_text(&lines),
            "allow\ttasks\tfirst  second\nallow\trollback\tthird\n"
        );
        assert_eq!(report_text(&[]), "", "no failures make an empty report");
    }
}
