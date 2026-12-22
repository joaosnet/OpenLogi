//! Runs a program as administrator through the shell's `runas` verb, and waits
//! for it. One Windows confirmation is shown to the user.
#![expect(
    unsafe_code,
    reason = "ShellExecuteExW and the process handle it returns are Win32 calls with no safe wrapper"
)]

use std::mem::size_of;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::camera_devices::wide;
use crate::elevate::{ElevateError, ElevatedRun};

/// The longest wait for the elevated step, in milliseconds. A step that is
/// still running after this is abandoned, not killed.
const ELEVATED_WAIT_MS: u32 = 120_000;

/// Runs `program` with `arguments` as administrator and waits for it to end,
/// for at most `ELEVATED_WAIT_MS`. Blocks: call it off the UI thread.
pub(crate) fn run_elevated(
    program: &Path,
    arguments: &[String],
) -> Result<ElevatedRun, ElevateError> {
    let verb = wide("runas");
    let file = wide(&program.to_string_lossy());
    let parameters = wide(&command_line(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: `info` and the three wide strings it points to are alive for the
    // whole call, and `cbSize` is the size of the struct.
    let started = unsafe { ShellExecuteExW(&raw mut info) } != 0;
    if !started {
        // SAFETY: `GetLastError` reads the calling thread's last error; no arguments.
        let code = unsafe { GetLastError() };
        return if code == ERROR_CANCELLED {
            Ok(ElevatedRun::Declined)
        } else {
            Err(ElevateError::Os(format!(
                "ShellExecuteExW failed with error {code}"
            )))
        };
    }
    let process = info.hProcess;
    if process.is_null() {
        return Err(ElevateError::Os(
            "the elevated process did not return a handle".to_owned(),
        ));
    }
    // SAFETY: `process` is the handle `ShellExecuteExW` returned (requested with
    // SEE_MASK_NOCLOSEPROCESS) and is closed exactly once on every path below.
    let waited = unsafe { WaitForSingleObject(process, ELEVATED_WAIT_MS) };
    if waited == WAIT_TIMEOUT {
        // SAFETY: closing the handle does not end the process; the handle is not used again.
        unsafe { CloseHandle(process) };
        return Err(ElevateError::Os(
            "the elevated step did not finish in time".to_owned(),
        ));
    }
    let mut exit_code = 0_u32;
    // SAFETY: `process` is still open here (closed below); `exit_code` is a valid
    // out-pointer.
    let exited = unsafe { GetExitCodeProcess(process, &raw mut exit_code) };
    // SAFETY: closes the handle opened by `ShellExecuteExW`; it is not used again.
    unsafe { CloseHandle(process) };
    if waited == u32::MAX || exited == 0 {
        return Err(ElevateError::Os(
            "could not read the elevated process result".to_owned(),
        ));
    }
    Ok(ElevatedRun::Finished { exit_code })
}

/// The parameter string of a command line: every argument quoted with the
/// standard Windows rule.
#[must_use]
pub(crate) fn command_line(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| quote_argument(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Wraps one argument in double quotes. Backslashes are literal unless they
/// precede a quote (or the closing quote), where each is doubled.
fn quote_argument(argument: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0_usize;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(character);
                backslashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_word_is_quoted() {
        assert_eq!(command_line(&["plain".to_owned()]), "\"plain\"");
    }

    #[test]
    fn arguments_are_joined_with_spaces() {
        assert_eq!(
            command_line(&["camera-permission".to_owned(), "allow".to_owned()]),
            "\"camera-permission\" \"allow\""
        );
    }

    #[test]
    fn a_word_with_spaces_stays_one_argument() {
        assert_eq!(command_line(&["a b".to_owned()]), "\"a b\"");
    }

    #[test]
    fn an_instance_id_keeps_its_backslashes_and_ampersands() {
        let id = "USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000";
        assert_eq!(
            command_line(&["allow-camera".to_owned(), id.to_owned()]),
            format!("\"allow-camera\" \"{id}\"")
        );
    }

    #[test]
    fn a_trailing_backslash_is_doubled_before_the_closing_quote() {
        assert_eq!(command_line(&["C:\\dir\\".to_owned()]), "\"C:\\dir\\\\\"");
    }

    #[test]
    fn an_embedded_quote_is_escaped() {
        assert_eq!(
            command_line(&["say \"hi\"".to_owned()]),
            "\"say \\\"hi\\\"\""
        );
    }

    #[test]
    fn backslashes_before_a_quote_are_doubled_and_the_quote_escaped() {
        assert_eq!(command_line(&["a\\\"b".to_owned()]), "\"a\\\\\\\"b\"");
    }

    #[test]
    fn an_empty_argument_is_an_empty_pair_of_quotes() {
        assert_eq!(command_line(&[String::new()]), "\"\"");
    }
}
