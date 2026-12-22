//! The elevated helper mode: `openlogi-agent.exe camera-permission <verb>`.
//!
//! Registering the camera switch tasks needs administrator rights, so the GUI
//! starts this mode elevated, once, and the process answers and exits before
//! the agent starts anything: no log file, no single-instance lock, no config,
//! no runtime.

use std::path::{Path, PathBuf};

use openlogi_hook::{
    CameraSourceState, allow_camera_switching, camera_source_state, install_camera_source,
    remove_camera_source, remove_camera_switching, system_cameras,
};

/// The subcommand word that selects this mode.
const COMMAND: &str = "camera-permission";

/// The camera source DLL, shipped next to the agent executable.
const SOURCE_DLL_NAME: &str = "openlogi_camera_source.dll";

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
    /// Register the switch tasks of every camera listed now, and install the
    /// camera source when it ships next to the agent.
    Allow,
    /// Register the switch tasks of one camera, by its instance id.
    AllowCamera(String),
    /// Remove every switch task OpenLogi registered, and the camera source.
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
    Some(answer_with(request, &Machine))
}

/// The side effects one request can have, behind a seam so the decisions can be
/// tested without touching the registry, the task scheduler or the file system.
trait Steps {
    /// Whether the process runs elevated.
    fn is_elevated(&self) -> bool;
    /// The instance ids of the cameras listed now.
    fn camera_ids(&self) -> Vec<String>;
    /// Registers the switch tasks of `ids`. `true` on success.
    fn allow_tasks(&self, ids: &[String]) -> bool;
    /// Removes the switch tasks OpenLogi registered. `true` on success.
    fn remove_tasks(&self) -> bool;
    /// Whether the camera source is supported and installed.
    fn source_state(&self) -> CameraSourceState;
    /// The camera source DLL next to the agent, when it exists.
    fn source_dll(&self) -> Option<PathBuf>;
    /// Installs the camera source from `dll`. `true` on success.
    fn install_source(&self, dll: &Path) -> bool;
    /// Removes the camera source. `true` on success.
    fn remove_source(&self) -> bool;
}

/// The real side effects.
struct Machine;

impl Steps for Machine {
    fn is_elevated(&self) -> bool {
        crate::elevation::is_elevated()
    }

    fn camera_ids(&self) -> Vec<String> {
        system_cameras()
            .into_iter()
            .map(|camera| camera.id)
            .collect()
    }

    fn allow_tasks(&self, ids: &[String]) -> bool {
        allow_camera_switching(ids).is_ok()
    }

    fn remove_tasks(&self) -> bool {
        remove_camera_switching().is_ok()
    }

    fn source_state(&self) -> CameraSourceState {
        camera_source_state(openlogi_camera_feed::SOURCE_CLSID)
    }

    fn source_dll(&self) -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dll = exe.parent()?.join(SOURCE_DLL_NAME);
        dll.is_file().then_some(dll)
    }

    fn install_source(&self, dll: &Path) -> bool {
        install_camera_source(openlogi_camera_feed::SOURCE_CLSID, dll).is_ok()
    }

    fn remove_source(&self) -> bool {
        remove_camera_source(openlogi_camera_feed::SOURCE_CLSID).is_ok()
    }
}

/// Carries out one request against `steps` and returns its exit code.
fn answer_with(request: Request, steps: &impl Steps) -> i32 {
    if request == Request::Invalid {
        return EXIT_INVALID;
    }
    if !steps.is_elevated() {
        return EXIT_NOT_ELEVATED;
    }
    let succeeded = match request {
        Request::Allow => allow_everything(steps),
        Request::AllowCamera(id) => steps.allow_tasks(std::slice::from_ref(&id)),
        Request::Remove => remove_everything(steps),
        Request::Invalid => return EXIT_INVALID,
    };
    if succeeded { EXIT_OK } else { EXIT_FAILED }
}

/// Registers the switch tasks, then installs the camera source when it is
/// supported and its DLL ships next to the agent. A failed install does not undo
/// the tasks, but the whole request still fails.
fn allow_everything(steps: &impl Steps) -> bool {
    let ids = steps.camera_ids();
    let tasks = steps.allow_tasks(&ids);
    let source = install_source_if_shipped(steps);
    tasks && source
}

/// Installs the camera source when the system supports it and the DLL exists.
/// Nothing to install counts as success.
fn install_source_if_shipped(steps: &impl Steps) -> bool {
    if steps.source_state() == CameraSourceState::Unsupported {
        return true;
    }
    steps
        .source_dll()
        .is_none_or(|dll| steps.install_source(&dll))
}

/// Removes the switch tasks and the camera source. Both are attempted even when
/// the first fails.
fn remove_everything(steps: &impl Steps) -> bool {
    let tasks = steps.remove_tasks();
    let source = steps.remove_source();
    tasks && source
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use openlogi_hook::CameraSourceState;

    use super::{
        EXIT_FAILED, EXIT_INVALID, EXIT_NOT_ELEVATED, EXIT_OK, Request, Steps, answer_with, parse,
    };

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    /// Records every call and answers from its fields.
    struct Fake {
        elevated: bool,
        state: CameraSourceState,
        dll: Option<PathBuf>,
        tasks_ok: bool,
        source_ok: bool,
        calls: RefCell<Vec<String>>,
    }

    impl Fake {
        fn ready() -> Self {
            Self {
                elevated: true,
                state: CameraSourceState::Installed,
                dll: Some(PathBuf::from(
                    r"C:\Program Files\OpenLogi\openlogi_camera_source.dll",
                )),
                tasks_ok: true,
                source_ok: true,
                calls: RefCell::new(Vec::new()),
            }
        }

        fn log(&self, call: String) -> bool {
            self.calls.borrow_mut().push(call);
            true
        }

        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl Steps for Fake {
        fn is_elevated(&self) -> bool {
            self.elevated
        }

        fn camera_ids(&self) -> Vec<String> {
            self.log("ids".to_owned());
            vec!["cam-1".to_owned()]
        }

        fn allow_tasks(&self, ids: &[String]) -> bool {
            self.log(format!("allow:{}", ids.join(",")));
            self.tasks_ok
        }

        fn remove_tasks(&self) -> bool {
            self.log("remove-tasks".to_owned());
            self.tasks_ok
        }

        fn source_state(&self) -> CameraSourceState {
            self.state
        }

        fn source_dll(&self) -> Option<PathBuf> {
            self.dll.clone()
        }

        fn install_source(&self, dll: &Path) -> bool {
            self.log(format!("install:{}", dll.display()));
            self.source_ok
        }

        fn remove_source(&self) -> bool {
            self.log("remove-source".to_owned());
            self.source_ok
        }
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

    #[test]
    fn allow_registers_the_tasks_and_installs_the_shipped_source() {
        let fake = Fake::ready();
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_OK);
        assert_eq!(
            fake.calls(),
            vec![
                "ids".to_owned(),
                "allow:cam-1".to_owned(),
                format!(
                    "install:{}",
                    r"C:\Program Files\OpenLogi\openlogi_camera_source.dll"
                ),
            ]
        );
    }

    #[test]
    fn allow_skips_the_install_on_an_unsupported_system() {
        let fake = Fake {
            state: CameraSourceState::Unsupported,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_OK);
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.starts_with("install:"))
        );
    }

    #[test]
    fn allow_skips_the_install_when_no_dll_ships_next_to_the_agent() {
        let fake = Fake {
            dll: None,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_OK);
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.starts_with("install:"))
        );
    }

    #[test]
    fn a_failed_install_keeps_the_tasks_but_fails_the_request() {
        let fake = Fake {
            source_ok: false,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_FAILED);
        assert!(fake.calls().contains(&"allow:cam-1".to_owned()));
    }

    #[test]
    fn a_failed_task_registration_fails_the_request() {
        let fake = Fake {
            tasks_ok: false,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_FAILED);
    }

    #[test]
    fn allow_camera_registers_one_camera_and_leaves_the_source_alone() {
        let fake = Fake::ready();
        let request = Request::AllowCamera("USB\\VID_1".to_owned());
        assert_eq!(answer_with(request, &fake), EXIT_OK);
        assert_eq!(fake.calls(), vec!["allow:USB\\VID_1".to_owned()]);
    }

    #[test]
    fn remove_attempts_both_steps_and_fails_if_either_does() {
        let fake = Fake::ready();
        assert_eq!(answer_with(Request::Remove, &fake), EXIT_OK);
        assert_eq!(
            fake.calls(),
            vec!["remove-tasks".to_owned(), "remove-source".to_owned()]
        );

        let tasks_fail = Fake {
            tasks_ok: false,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Remove, &tasks_fail), EXIT_FAILED);
        assert!(tasks_fail.calls().contains(&"remove-source".to_owned()));

        let source_fails = Fake {
            source_ok: false,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Remove, &source_fails), EXIT_FAILED);
    }

    #[test]
    fn an_unelevated_process_changes_nothing() {
        let fake = Fake {
            elevated: false,
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Allow, &fake), EXIT_NOT_ELEVATED);
        assert_eq!(answer_with(Request::Remove, &fake), EXIT_NOT_ELEVATED);
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn an_invalid_request_is_refused_before_anything_runs() {
        let fake = Fake::ready();
        assert_eq!(answer_with(Request::Invalid, &fake), EXIT_INVALID);
        assert!(fake.calls().is_empty());
    }
}
