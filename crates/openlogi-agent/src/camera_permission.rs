//! The elevated helper mode: `openlogi-agent.exe camera-permission <verb>`.
//!
//! Registering the camera switch tasks needs administrator rights, so the GUI
//! starts this mode elevated, once, and the process answers and exits before
//! the agent starts anything: no log file, no single-instance lock, no config,
//! no runtime.

use openlogi_hook::{allow_camera_switching, remove_camera_switching, system_cameras};

/// The subcommand word that selects this mode.
const COMMAND: &str = "camera-permission";

/// Exit code: the request succeeded.
const EXIT_OK: i32 = 0;
/// Exit code: the operating system refused the change.
const EXIT_FAILED: i32 = 1;
/// Exit code: the arguments name no known verb.
const EXIT_INVALID: i32 = 2;
/// Exit code: the process is not elevated, so nothing was changed.
const EXIT_NOT_ELEVATED: i32 = 3;

/// What the elevated helper was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Register the switch tasks of every camera listed now.
    Allow,
    /// Register the switch tasks of one camera, by its instance id.
    AllowCamera(String),
    /// Remove every switch task OpenLogi registered.
    Remove,
    /// The arguments start with the subcommand word but name no known verb.
    Invalid,
}

/// Reads the arguments after the program name. `None` when they do not select
/// this mode, which means a normal agent start.
#[must_use]
pub fn parse(arguments: &[String]) -> Option<Request> {
    match arguments {
        [command, rest @ ..] if command == COMMAND => Some(match rest {
            [verb] if verb == "allow" => Request::Allow,
            [verb, id] if verb == "allow-camera" => Request::AllowCamera(id.clone()),
            [verb] if verb == "remove" => Request::Remove,
            _ => Request::Invalid,
        }),
        _ => None,
    }
}

/// Answers the elevated helper mode if the process was started in it, and
/// returns the exit code. `None` when the process is a normal agent start.
#[must_use]
pub fn answer_if_asked() -> Option<i32> {
    let arguments: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let request = parse(&arguments)?;
    Some(answer(request))
}

/// Carries out one request and returns its exit code.
fn answer(request: Request) -> i32 {
    if request == Request::Invalid {
        return EXIT_INVALID;
    }
    if !crate::elevation::is_elevated() {
        return EXIT_NOT_ELEVATED;
    }
    let result = match request {
        Request::Allow => {
            let ids: Vec<String> = system_cameras()
                .into_iter()
                .map(|camera| camera.id)
                .collect();
            allow_camera_switching(&ids)
        }
        Request::AllowCamera(id) => allow_camera_switching(std::slice::from_ref(&id)),
        Request::Remove => remove_camera_switching(),
        Request::Invalid => return EXIT_INVALID,
    };
    match result {
        Ok(()) => EXIT_OK,
        Err(_) => EXIT_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::{Request, parse};

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn the_three_verbs_are_parsed() {
        assert_eq!(
            parse(&args(&["camera-permission", "allow"])),
            Some(Request::Allow)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "allow-camera", "USB\\VID_1"])),
            Some(Request::AllowCamera("USB\\VID_1".to_owned()))
        );
        assert_eq!(
            parse(&args(&["camera-permission", "remove"])),
            Some(Request::Remove)
        );
    }

    #[test]
    fn a_normal_start_is_not_this_mode() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&args(&["--some-flag"])), None);
        assert_eq!(parse(&args(&["camera"])), None);
    }

    #[test]
    fn an_unknown_or_malformed_verb_is_invalid() {
        assert_eq!(parse(&args(&["camera-permission"])), Some(Request::Invalid));
        assert_eq!(
            parse(&args(&["camera-permission", "deny"])),
            Some(Request::Invalid)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "allow", "extra"])),
            Some(Request::Invalid)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "allow-camera"])),
            Some(Request::Invalid)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "remove", "x"])),
            Some(Request::Invalid)
        );
    }
}
