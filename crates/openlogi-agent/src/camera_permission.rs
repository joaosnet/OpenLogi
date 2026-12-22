//! The elevated helper mode: `openlogi-agent.exe camera-permission <verb>`.
//!
//! Registering the camera switch tasks and installing the virtual camera need
//! administrator rights, so the GUI starts this mode elevated, once per consent,
//! and the process answers and exits before the agent starts anything: no log
//! file, no single-instance lock, no config, no runtime.
//!
//! The two consents are separate: `allow` and `allow-camera` only register switch
//! tasks, `allow-virtual-camera` only installs the camera source, and `remove` and
//! `remove-virtual-camera` undo one without the other. The verbs that allow tasks
//! take the SID of the user who asked, because Windows may run this process as
//! another administrator.
//!
//! The answer is an exit code plus a result file at `<Program Files>\OpenLogi\
//! camera-permission.log` (see `write_camera_report` in `openlogi_hook`). An
//! elevated run deletes the old file when it starts and writes a new one only
//! when a step failed: one tab-separated line per failure, `<verb>\t<step>\t<OS
//! error text>`, where the step is `tasks`, `source` or `rollback`. A run that
//! succeeds leaves no file. A run that is not elevated changes nothing and writes
//! nothing; its exit code says so. The GUI reads the file only after a non-zero
//! exit, so the reason a request failed is kept.

use std::path::{Path, PathBuf};

use openlogi_hook::{
    CameraError, CameraSourceState, allow_camera_switching, camera_permission, camera_source_state,
    forget_camera_switching, install_camera_source, remove_camera_source, remove_camera_switching,
    system_cameras, write_camera_report,
};

/// The subcommand word that selects this mode.
const COMMAND: &str = "camera-permission";

/// The camera source DLL, shipped next to the agent executable.
const SOURCE_DLL_NAME: &str = "openlogi_camera_source.dll";

/// Exit code: the request succeeded.
const EXIT_OK: i32 = 0;
/// Exit code: the arguments name no known verb.
const EXIT_INVALID: i32 = 2;
/// Exit code: the process is not elevated, so nothing was changed.
const EXIT_NOT_ELEVATED: i32 = 3;
/// Exit code: the switch tasks were not registered, or not removed.
const EXIT_TASKS_FAILED: i32 = 4;
/// Exit code: the camera source did not install, or was not removed.
const EXIT_SOURCE_FAILED: i32 = 5;

/// What the elevated helper was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Register the switch tasks of every camera listed now.
    Allow {
        /// The SID of the only user, besides administrators, who may start them.
        account: String,
    },
    /// Register the switch tasks of one camera.
    AllowCamera {
        /// The SID of the only user, besides administrators, who may start them.
        account: String,
        /// The instance id of the camera.
        id: String,
    },
    /// Install the camera source that ships next to the agent.
    AllowVirtualCamera,
    /// Remove every switch task OpenLogi registered.
    Remove,
    /// Remove the camera source.
    RemoveVirtualCamera,
    /// The arguments start with the subcommand word but name no known verb.
    Invalid,
}

/// Reads the arguments after the program name. `None` when they do not select
/// this mode, which means a normal agent start.
#[must_use]
pub fn parse(arguments: &[String]) -> Option<Request> {
    match arguments {
        [command, rest @ ..] if command == COMMAND => Some(match rest {
            [verb, account] if verb == "allow" => Request::Allow {
                account: account.clone(),
            },
            [verb, account, id] if verb == "allow-camera" => Request::AllowCamera {
                account: account.clone(),
                id: id.clone(),
            },
            [verb] if verb == "allow-virtual-camera" => Request::AllowVirtualCamera,
            [verb] if verb == "remove" => Request::Remove,
            [verb] if verb == "remove-virtual-camera" => Request::RemoveVirtualCamera,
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
/// Failing steps return the Windows error text.
trait Steps {
    /// Whether the process runs elevated.
    fn is_elevated(&self) -> bool;
    /// The instance ids of the cameras listed now.
    fn camera_ids(&self) -> Vec<String>;
    /// Whether the switch tasks of `id` are already registered.
    fn is_permitted(&self, id: &str) -> bool;
    /// Registers the switch tasks of `ids` for the user `account`. Every refused
    /// task is one entry of the error, so each becomes its own report line.
    fn allow_tasks(&self, ids: &[String], account: &str) -> Result<(), Vec<String>>;
    /// Deletes the switch tasks of `ids` only.
    fn forget_tasks(&self, ids: &[String]) -> Result<(), String>;
    /// Removes every switch task OpenLogi registered.
    fn remove_tasks(&self) -> Result<(), String>;
    /// Whether the camera source is supported and installed.
    fn source_state(&self) -> CameraSourceState;
    /// The camera source DLL next to the agent, when it exists.
    fn source_dll(&self) -> Option<PathBuf>;
    /// Installs the camera source from `dll`.
    fn install_source(&self, dll: &Path) -> Result<(), String>;
    /// Removes the camera source.
    fn remove_source(&self) -> Result<(), String>;
    /// Replaces the result file with `lines`. No lines removes the file.
    fn write_report(&self, lines: &[String]);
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

    fn is_permitted(&self, id: &str) -> bool {
        camera_permission().covers(id)
    }

    fn allow_tasks(&self, ids: &[String], account: &str) -> Result<(), Vec<String>> {
        allow_camera_switching(ids, account).map_err(|error| match error {
            CameraError::TaskFailures(failures) => failures,
            other => vec![other.to_string()],
        })
    }

    fn forget_tasks(&self, ids: &[String]) -> Result<(), String> {
        forget_camera_switching(ids).map_err(|error| error.to_string())
    }

    fn remove_tasks(&self) -> Result<(), String> {
        remove_camera_switching().map_err(|error| error.to_string())
    }

    fn source_state(&self) -> CameraSourceState {
        camera_source_state(openlogi_camera_feed::SOURCE_CLSID)
    }

    fn source_dll(&self) -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dll = exe.parent()?.join(SOURCE_DLL_NAME);
        dll.is_file().then_some(dll)
    }

    fn install_source(&self, dll: &Path) -> Result<(), String> {
        install_camera_source(openlogi_camera_feed::SOURCE_CLSID, dll)
            .map_err(|error| error.to_string())
    }

    fn remove_source(&self) -> Result<(), String> {
        remove_camera_source(openlogi_camera_feed::SOURCE_CLSID).map_err(|error| error.to_string())
    }

    fn write_report(&self, lines: &[String]) {
        // The GUI treats a missing or stale file as "no details"; there is no
        // better place to report a failure to write it, so the error is dropped.
        let _ = write_camera_report(lines);
    }
}

/// Carries out one request against `steps`, writes the result file, and returns
/// the exit code. A run that is not elevated returns before touching the file.
fn answer_with(request: Request, steps: &impl Steps) -> i32 {
    if request == Request::Invalid {
        return EXIT_INVALID;
    }
    if !steps.is_elevated() {
        return EXIT_NOT_ELEVATED;
    }
    // An old result file never describes this request: it is removed first, and
    // written again below only when a step fails.
    steps.write_report(&[]);
    let (lines, code) = match request {
        Request::Allow { account } => {
            let ids = steps.camera_ids();
            allow_request(steps, "allow", &ids, &account)
        }
        Request::AllowCamera { account, id } => {
            allow_request(steps, "allow-camera", std::slice::from_ref(&id), &account)
        }
        Request::AllowVirtualCamera => install_virtual_camera(steps),
        Request::Remove => removal("remove", "tasks", steps.remove_tasks(), EXIT_TASKS_FAILED),
        Request::RemoveVirtualCamera => removal(
            "remove-virtual-camera",
            "source",
            steps.remove_source(),
            EXIT_SOURCE_FAILED,
        ),
        Request::Invalid => return EXIT_INVALID,
    };
    steps.write_report(&lines);
    code
}

/// One line of the result file.
fn report_line(verb: &str, step: &str, error: &str) -> String {
    format!("{verb}\t{step}\t{error}")
}

/// Registers the switch tasks of `ids` for the user `account`.
///
/// Rollback rule: a failed allow leaves nothing new behind. The switch tasks of
/// an id are removed again when this request was the one that registered them,
/// meaning the id was not permitted before the run. A failed rollback is reported
/// as a `rollback` line, and the exit code still names the step that failed first.
fn allow_request(
    steps: &impl Steps,
    verb: &str,
    ids: &[String],
    account: &str,
) -> (Vec<String>, i32) {
    let new_ids: Vec<String> = ids
        .iter()
        .filter(|id| !steps.is_permitted(id))
        .cloned()
        .collect();
    let Err(failures) = steps.allow_tasks(ids, account) else {
        return (Vec::new(), EXIT_OK);
    };
    let mut lines = failures
        .iter()
        .map(|failure| report_line(verb, "tasks", failure))
        .collect();
    roll_back_tasks(steps, verb, &new_ids, &mut lines);
    (lines, EXIT_TASKS_FAILED)
}

/// Deletes the switch tasks that this request registered. Nothing to delete is
/// success, and a failure is reported as a `rollback` line.
fn roll_back_tasks(steps: &impl Steps, verb: &str, new_ids: &[String], lines: &mut Vec<String>) {
    if new_ids.is_empty() {
        return;
    }
    if let Err(error) = steps.forget_tasks(new_ids) {
        lines.push(report_line(verb, "rollback", &error));
    }
}

/// Installs the camera source, and nothing else. The user asked for exactly this,
/// so a system or an install without it is a failure. A source that this run
/// installed only in part is removed again; one that was there before stays.
fn install_virtual_camera(steps: &impl Steps) -> (Vec<String>, i32) {
    const VERB: &str = "allow-virtual-camera";
    let failed = |error: &str| vec![report_line(VERB, "source", error)];
    let before = steps.source_state();
    if before == CameraSourceState::Unsupported {
        return (
            failed("this version of Windows has no virtual cameras"),
            EXIT_SOURCE_FAILED,
        );
    }
    let Some(dll) = steps.source_dll() else {
        return (
            failed(&format!("{SOURCE_DLL_NAME} is not next to the agent")),
            EXIT_SOURCE_FAILED,
        );
    };
    let Err(error) = steps.install_source(&dll) else {
        return (Vec::new(), EXIT_OK);
    };
    let mut lines = failed(&error);
    if before != CameraSourceState::Installed
        && let Err(error) = steps.remove_source()
    {
        lines.push(report_line(VERB, "rollback", &error));
    }
    (lines, EXIT_SOURCE_FAILED)
}

/// The report lines and the exit code of one removal, which fails with `failure`.
fn removal(
    verb: &str,
    step: &str,
    outcome: Result<(), String>,
    failure: i32,
) -> (Vec<String>, i32) {
    match outcome {
        Ok(()) => (Vec::new(), EXIT_OK),
        Err(error) => (vec![report_line(verb, step, &error)], failure),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use openlogi_hook::CameraSourceState;

    use super::{
        EXIT_INVALID, EXIT_NOT_ELEVATED, EXIT_OK, EXIT_SOURCE_FAILED, EXIT_TASKS_FAILED, Request,
        Steps, answer_with, parse,
    };

    const ACCOUNT: &str = "S-1-5-21-1-2-3-1001";

    fn allow() -> Request {
        Request::Allow {
            account: ACCOUNT.to_owned(),
        }
    }

    fn allow_camera(id: &str) -> Request {
        Request::AllowCamera {
            account: ACCOUNT.to_owned(),
            id: id.to_owned(),
        }
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    /// Records every call and answers from its fields. A `Some` error makes that
    /// step fail with that text.
    struct Fake {
        elevated: bool,
        state: CameraSourceState,
        dll: Option<PathBuf>,
        ids: Vec<String>,
        permitted: Vec<String>,
        allow_error: Vec<String>,
        forget_error: Option<String>,
        remove_tasks_error: Option<String>,
        install_error: Option<String>,
        remove_source_error: Option<String>,
        calls: RefCell<Vec<String>>,
        report: RefCell<Vec<String>>,
    }

    impl Fake {
        fn ready() -> Self {
            Self {
                elevated: true,
                state: CameraSourceState::Installed,
                dll: Some(PathBuf::from(
                    r"C:\Program Files\OpenLogi\openlogi_camera_source.dll",
                )),
                ids: vec!["cam-1".to_owned()],
                permitted: Vec::new(),
                allow_error: Vec::new(),
                forget_error: None,
                remove_tasks_error: None,
                install_error: None,
                remove_source_error: None,
                calls: RefCell::new(Vec::new()),
                report: RefCell::new(Vec::new()),
            }
        }

        fn fresh() -> Self {
            Self {
                state: CameraSourceState::NotInstalled,
                ..Self::ready()
            }
        }

        fn log(&self, call: String) {
            self.calls.borrow_mut().push(call);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }

        fn report(&self) -> Vec<String> {
            self.report.borrow().clone()
        }
    }

    fn outcome(error: Option<&str>) -> Result<(), String> {
        error.map_or(Ok(()), |text| Err(text.to_owned()))
    }

    impl Steps for Fake {
        fn is_elevated(&self) -> bool {
            self.elevated
        }

        fn camera_ids(&self) -> Vec<String> {
            self.log("ids".to_owned());
            self.ids.clone()
        }

        fn is_permitted(&self, id: &str) -> bool {
            self.permitted.iter().any(|permitted| permitted == id)
        }

        fn allow_tasks(&self, ids: &[String], account: &str) -> Result<(), Vec<String>> {
            assert_eq!(account, ACCOUNT, "the tasks are for the user who asked");
            self.log(format!("allow:{}", ids.join(",")));
            if ids.is_empty() {
                return Err(vec!["not a physical camera of this PC".to_owned()]);
            }
            if self.allow_error.is_empty() {
                Ok(())
            } else {
                Err(self.allow_error.clone())
            }
        }

        fn forget_tasks(&self, ids: &[String]) -> Result<(), String> {
            self.log(format!("forget:{}", ids.join(",")));
            outcome(self.forget_error.as_deref())
        }

        fn remove_tasks(&self) -> Result<(), String> {
            self.log("remove-tasks".to_owned());
            outcome(self.remove_tasks_error.as_deref())
        }

        fn source_state(&self) -> CameraSourceState {
            self.state
        }

        fn source_dll(&self) -> Option<PathBuf> {
            self.dll.clone()
        }

        fn install_source(&self, dll: &Path) -> Result<(), String> {
            self.log(format!("install:{}", dll.display()));
            outcome(self.install_error.as_deref())
        }

        fn remove_source(&self) -> Result<(), String> {
            self.log("remove-source".to_owned());
            outcome(self.remove_source_error.as_deref())
        }

        fn write_report(&self, lines: &[String]) {
            *self.report.borrow_mut() = lines.to_vec();
        }
    }

    #[test]
    fn every_verb_is_parsed() {
        assert_eq!(
            parse(&args(&["camera-permission", "allow", ACCOUNT])),
            Some(allow())
        );
        assert_eq!(
            parse(&args(&[
                "camera-permission",
                "allow-camera",
                ACCOUNT,
                "USB\\VID_1"
            ])),
            Some(allow_camera("USB\\VID_1"))
        );
        assert_eq!(
            parse(&args(&["camera-permission", "allow-virtual-camera"])),
            Some(Request::AllowVirtualCamera)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "remove"])),
            Some(Request::Remove)
        );
        assert_eq!(
            parse(&args(&["camera-permission", "remove-virtual-camera"])),
            Some(Request::RemoveVirtualCamera)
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
        for words in [
            &["camera-permission"][..],
            &["camera-permission", "deny"],
            // A request that names no account is refused, never widened.
            &["camera-permission", "allow"],
            &["camera-permission", "allow", ACCOUNT, "extra"],
            &["camera-permission", "allow-camera"],
            &["camera-permission", "allow-camera", "USB\\VID_1"],
            &["camera-permission", "allow-virtual-camera", "x"],
            &["camera-permission", "remove", "x"],
        ] {
            assert_eq!(parse(&args(words)), Some(Request::Invalid), "{words:?}");
        }
    }

    #[test]
    fn allowing_the_switch_never_installs_the_virtual_camera() {
        let fake = Fake::fresh();
        assert_eq!(answer_with(allow(), &fake), EXIT_OK);
        assert_eq!(
            fake.calls(),
            vec!["ids".to_owned(), "allow:cam-1".to_owned()]
        );
        assert!(fake.report().is_empty(), "a success leaves an empty report");
    }

    #[test]
    fn allowing_the_virtual_camera_only_installs_its_source() {
        let fake = Fake::fresh();
        assert_eq!(answer_with(Request::AllowVirtualCamera, &fake), EXIT_OK);
        assert_eq!(
            fake.calls(),
            vec![format!(
                "install:{}",
                r"C:\Program Files\OpenLogi\openlogi_camera_source.dll"
            )]
        );
        assert!(fake.report().is_empty(), "a success leaves an empty report");
    }

    #[test]
    fn a_virtual_camera_that_cannot_be_installed_here_is_a_failure() {
        let unsupported = Fake {
            state: CameraSourceState::Unsupported,
            ..Fake::ready()
        };
        let not_shipped = Fake {
            dll: None,
            ..Fake::fresh()
        };
        for fake in [unsupported, not_shipped] {
            assert_eq!(
                answer_with(Request::AllowVirtualCamera, &fake),
                EXIT_SOURCE_FAILED
            );
            assert!(fake.calls().is_empty(), "nothing is installed or removed");
            assert_eq!(fake.report().len(), 1, "the reason is reported");
        }
    }

    #[test]
    fn a_failed_task_registration_is_reported_with_its_os_text() {
        let fake = Fake {
            allow_error: vec!["Access is denied. (0x80070005)".to_owned()],
            ..Fake::fresh()
        };
        assert_eq!(answer_with(allow(), &fake), EXIT_TASKS_FAILED);
        assert_eq!(
            fake.report(),
            vec!["allow\ttasks\tAccess is denied. (0x80070005)".to_owned()]
        );
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.starts_with("install:")),
            "the source is not touched when the tasks failed"
        );
    }

    #[test]
    fn a_failed_task_registration_rolls_back_only_the_cameras_it_added() {
        let fake = Fake {
            allow_error: vec!["denied".to_owned()],
            permitted: vec!["cam-1".to_owned()],
            ids: vec!["cam-1".to_owned(), "cam-2".to_owned()],
            ..Fake::fresh()
        };
        assert_eq!(answer_with(allow(), &fake), EXIT_TASKS_FAILED);
        assert!(fake.calls().contains(&"forget:cam-2".to_owned()));
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.starts_with("forget:cam-1")),
            "a camera that was already permitted keeps its tasks"
        );
        assert_eq!(fake.report(), vec!["allow\ttasks\tdenied".to_owned()]);
    }

    #[test]
    fn a_failed_source_install_is_undone_and_leaves_the_tasks_alone() {
        let fake = Fake {
            install_error: Some("copy failed".to_owned()),
            remove_source_error: Some("in use".to_owned()),
            ..Fake::fresh()
        };
        assert_eq!(
            answer_with(Request::AllowVirtualCamera, &fake),
            EXIT_SOURCE_FAILED
        );
        assert_eq!(fake.calls().last(), Some(&"remove-source".to_owned()));
        assert!(!fake.calls().iter().any(|call| call.starts_with("forget:")));
        assert_eq!(
            fake.report(),
            vec![
                "allow-virtual-camera\tsource\tcopy failed".to_owned(),
                "allow-virtual-camera\trollback\tin use".to_owned(),
            ]
        );
    }

    #[test]
    fn a_source_installed_before_the_run_stays_when_a_later_install_fails() {
        let fake = Fake {
            install_error: Some("copy failed".to_owned()),
            ..Fake::ready()
        };
        assert_eq!(
            answer_with(Request::AllowVirtualCamera, &fake),
            EXIT_SOURCE_FAILED
        );
        assert!(!fake.calls().contains(&"remove-source".to_owned()));
    }

    #[test]
    fn a_failed_rollback_is_reported_as_its_own_line() {
        let fake = Fake {
            allow_error: vec!["denied".to_owned()],
            forget_error: Some("the task is busy".to_owned()),
            ..Fake::fresh()
        };
        assert_eq!(answer_with(allow(), &fake), EXIT_TASKS_FAILED);
        assert_eq!(
            fake.report(),
            vec![
                "allow\ttasks\tdenied".to_owned(),
                "allow\trollback\tthe task is busy".to_owned(),
            ]
        );
    }

    #[test]
    fn zero_cameras_fail_the_tasks_step_and_skip_the_source() {
        let fake = Fake {
            ids: Vec::new(),
            ..Fake::fresh()
        };
        assert_eq!(answer_with(allow(), &fake), EXIT_TASKS_FAILED);
        assert_eq!(
            fake.report(),
            vec!["allow\ttasks\tnot a physical camera of this PC".to_owned()]
        );
        assert!(
            fake.calls()
                .iter()
                .all(|call| !call.starts_with("install:"))
        );
    }

    #[test]
    fn allow_camera_registers_one_camera_and_leaves_the_source_alone() {
        let fake = Fake::fresh();
        let request = allow_camera("USB\\VID_1");
        assert_eq!(answer_with(request, &fake), EXIT_OK);
        assert_eq!(fake.calls(), vec!["allow:USB\\VID_1".to_owned()]);
    }

    #[test]
    fn a_failed_allow_camera_is_reported_under_its_own_verb() {
        let fake = Fake {
            allow_error: vec!["denied".to_owned()],
            ..Fake::fresh()
        };
        let request = allow_camera("USB\\VID_1");
        assert_eq!(answer_with(request, &fake), EXIT_TASKS_FAILED);
        assert_eq!(
            fake.report(),
            vec!["allow-camera\ttasks\tdenied".to_owned()]
        );
    }

    #[test]
    fn each_removal_undoes_only_its_own_consent() {
        let tasks = Fake::ready();
        assert_eq!(answer_with(Request::Remove, &tasks), EXIT_OK);
        assert_eq!(tasks.calls(), vec!["remove-tasks".to_owned()]);

        let source = Fake::ready();
        assert_eq!(answer_with(Request::RemoveVirtualCamera, &source), EXIT_OK);
        assert_eq!(source.calls(), vec!["remove-source".to_owned()]);
    }

    #[test]
    fn a_failed_removal_is_reported_with_its_os_text() {
        let fake = Fake {
            remove_tasks_error: Some("denied".to_owned()),
            remove_source_error: Some("in use".to_owned()),
            ..Fake::ready()
        };
        assert_eq!(answer_with(Request::Remove, &fake), EXIT_TASKS_FAILED);
        assert_eq!(fake.report(), vec!["remove\ttasks\tdenied".to_owned()]);
        assert_eq!(
            answer_with(Request::RemoveVirtualCamera, &fake),
            EXIT_SOURCE_FAILED
        );
        assert_eq!(
            fake.report(),
            vec!["remove-virtual-camera\tsource\tin use".to_owned()]
        );
    }

    #[test]
    fn an_unelevated_process_changes_nothing_and_writes_no_report() {
        let fake = Fake {
            elevated: false,
            ..Fake::ready()
        };
        *fake.report.borrow_mut() = vec!["an earlier failure".to_owned()];
        assert_eq!(answer_with(allow(), &fake), EXIT_NOT_ELEVATED);
        assert_eq!(answer_with(Request::Remove, &fake), EXIT_NOT_ELEVATED);
        assert!(
            fake.calls().is_empty(),
            "nothing is changed without elevation"
        );
        assert_eq!(
            fake.report(),
            vec!["an earlier failure".to_owned()],
            "the report is neither written nor removed without elevation"
        );
    }

    #[test]
    fn an_elevated_run_clears_the_old_report_first() {
        let fake = Fake::fresh();
        *fake.report.borrow_mut() = vec!["an earlier failure".to_owned()];
        assert_eq!(answer_with(allow(), &fake), EXIT_OK);
        assert!(fake.report().is_empty(), "a success leaves no report");
    }

    #[test]
    fn every_refused_task_is_its_own_report_line() {
        let fake = Fake {
            allow_error: vec![
                "cam-1-off: 0x80070005 Access is denied.".to_owned(),
                "cam-1-on: 0x80070005 Access is denied.".to_owned(),
            ],
            ..Fake::fresh()
        };
        assert_eq!(answer_with(allow(), &fake), EXIT_TASKS_FAILED);
        assert_eq!(
            fake.report(),
            vec![
                "allow\ttasks\tcam-1-off: 0x80070005 Access is denied.".to_owned(),
                "allow\ttasks\tcam-1-on: 0x80070005 Access is denied.".to_owned(),
            ]
        );
    }
    #[test]
    fn an_invalid_request_is_refused_before_anything_runs() {
        let fake = Fake::ready();
        assert_eq!(answer_with(Request::Invalid, &fake), EXIT_INVALID);
        assert!(fake.calls().is_empty());
    }
}
