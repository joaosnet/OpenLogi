//! The camera list, the camera rows, the camera choices, and the permission
//! change flow. The tests inject their own cameras, permission, and elevated
//! runner, and never read the real devices or start an elevated process.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, TestAppContext};
use openlogi_core::config::{
    CameraPlaceholder, CameraTargets, ChosenCamera, Config, ImageFit, PlaceholderFallback,
};
use openlogi_hook::{
    CameraConnection, CameraPermission, CameraPower, CameraSourceState, ElevateError, ElevatedRun,
    SystemCamera, camera_key,
};

use crate::services::assets::AssetResolver;
use crate::state::system_cameras::{CameraRequestOutcome, ElevatedRunner, run_camera_request};
use crate::state::{
    AppState, CameraPermissionRequest, CameraRow, CameraStatus, ChoiceStatus, ImageFile, Sources,
    StateEvent, camera_rows,
};

/// The user every fake run asks for.
const ACCOUNT: &str = "S-1-5-21-1-2-3-1001";

/// An elevated runner that records its arguments and always gives `answer`.
pub(crate) struct FakeRunner {
    /// The arguments of every call, in order.
    pub(crate) calls: Mutex<Vec<Vec<String>>>,
    /// What every call returns.
    answer: Result<ElevatedRun, ElevateError>,
    /// The user the runner reports.
    account: Option<String>,
}

impl FakeRunner {
    /// A runner that answers every call with `answer`.
    pub(crate) fn answering(answer: Result<ElevatedRun, ElevateError>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            answer,
            account: Some(ACCOUNT.to_owned()),
        })
    }
}

impl ElevatedRunner for FakeRunner {
    fn run(&self, arguments: &[String]) -> Result<ElevatedRun, ElevateError> {
        self.calls
            .lock()
            .expect("the fake runner lock is not poisoned")
            .push(arguments.to_vec());
        self.answer.clone()
    }

    fn account(&self) -> Option<String> {
        self.account.clone()
    }
}

fn camera(id: &str, name: &str, connected: bool) -> SystemCamera {
    SystemCamera {
        id: id.to_owned(),
        name: name.to_owned(),
        connection: if connected {
            CameraConnection::Connected {
                power: CameraPower::On,
            }
        } else {
            CameraConnection::Disconnected
        },
    }
}

fn chosen(id: &str, name: &str) -> ChosenCamera {
    ChosenCamera {
        id: id.to_owned(),
        name: name.to_owned(),
    }
}

/// A permission that covers exactly the listed instance ids.
fn permission(ids: &[&str]) -> CameraPermission {
    CameraPermission {
        cameras: ids.iter().map(|id| camera_key(id)).collect::<BTreeSet<_>>(),
    }
}

fn state() -> AppState {
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    AppState::new(Sources::in_memory(
        Config::ephemeral(),
        &AssetResolver::new(),
        commands,
    ))
}

fn row(id: &str, name: &str, status: CameraStatus, chosen: bool, allowed: bool) -> CameraRow {
    CameraRow {
        id: id.to_owned(),
        name: name.to_owned(),
        status,
        chosen,
        allowed,
    }
}

#[test]
fn rows_list_the_connected_cameras_then_chosen_ones_that_are_not_connected() {
    let catalog = [
        camera("a", "Webcam", true),
        camera("b", "Old cam", false),
        camera("c", "Dock cam", true),
    ];
    let chosen_list = [chosen("c", "Dock cam"), chosen("d", "Gone cam")];

    assert_eq!(
        camera_rows(&catalog, &chosen_list, &permission(&["c"])),
        vec![
            row("a", "Webcam", CameraStatus::Connected, false, false),
            row("c", "Dock cam", CameraStatus::Connected, true, true),
            row("d", "Gone cam", CameraStatus::Disconnected, true, false),
        ]
    );
}

#[test]
fn a_chosen_camera_listed_as_disconnected_is_a_disconnected_row() {
    let catalog = [camera("b", "Old cam", false)];

    assert_eq!(
        camera_rows(
            &catalog,
            &[chosen("b", "Old cam")],
            &CameraPermission::default()
        ),
        vec![row("b", "Old cam", CameraStatus::Disconnected, true, false)]
    );
}

#[test]
fn a_new_camera_list_is_stored_and_reported_only_when_it_changes() {
    let mut state = state();
    let cameras = vec![camera("a", "Webcam", true)];
    let access = permission(&["a"]);

    assert_eq!(
        state.set_system_cameras(cameras.clone(), access.clone()),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.cameras(), cameras.as_slice());
    assert_eq!(state.camera_access(), &access);
    assert_eq!(state.set_system_cameras(cameras, access), []);
}

#[test]
fn the_camera_targets_are_stored() {
    let mut state = state();

    assert_eq!(
        state.commit_camera_targets(CameraTargets::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.app_settings().privacy.cameras, CameraTargets::Chosen);
    assert_eq!(
        state.commit_camera_targets(CameraTargets::Chosen),
        [StateEvent::SettingsChanged]
    );
}

#[test]
fn choosing_a_camera_adds_it_once_and_unchoosing_removes_it() {
    let mut state = state();

    assert_eq!(
        state.commit_camera_chosen(&chosen("a", "Webcam"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.commit_camera_chosen(&chosen("a", "Webcam"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.chosen_cameras,
        vec![chosen("a", "Webcam")]
    );

    assert_eq!(
        state.commit_camera_chosen(&chosen("a", "Webcam"), ChoiceStatus::NotChosen),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().privacy.chosen_cameras.is_empty());
    assert_eq!(
        state.commit_camera_chosen(&chosen("a", "Webcam"), ChoiceStatus::NotChosen),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().privacy.chosen_cameras.is_empty());
}

#[test]
fn a_second_camera_request_is_ignored_while_one_runs() {
    let mut state = state();

    assert!(state.start_camera_request().is_some());
    assert!(state.start_camera_request().is_none());
    state.finish_camera_request();
    assert!(state.start_camera_request().is_some());
}

#[test]
fn each_permission_change_passes_the_arguments_the_agent_expects() {
    let account = ACCOUNT.to_owned();
    for (request, expected) in [
        (
            CameraPermissionRequest::AllCameras,
            vec!["camera-permission", "allow", ACCOUNT],
        ),
        (
            CameraPermissionRequest::OneCamera("cam-a".to_owned()),
            vec!["camera-permission", "allow-camera", ACCOUNT, "cam-a"],
        ),
        (
            CameraPermissionRequest::Remove,
            vec!["camera-permission", "remove"],
        ),
        (
            CameraPermissionRequest::AllowVirtualCamera,
            vec!["camera-permission", "allow-virtual-camera"],
        ),
        (
            CameraPermissionRequest::RemoveVirtualCamera,
            vec!["camera-permission", "remove-virtual-camera"],
        ),
    ] {
        let arguments = request
            .arguments(|| Some(account.clone()))
            .expect("the user is known");
        assert_eq!(arguments, expected, "{request:?}");
    }
}

/// Without a known user the switch tasks would have nobody to belong to, so the
/// elevation prompt never appears. The other changes do not need one.
#[test]
fn an_unknown_user_stops_only_the_changes_that_need_one() {
    let runner = FakeRunner {
        calls: Mutex::new(Vec::new()),
        answer: Ok(ElevatedRun::Finished { exit_code: 0 }),
        account: None,
    };

    for request in [
        CameraPermissionRequest::AllCameras,
        CameraPermissionRequest::OneCamera("cam-a".to_owned()),
    ] {
        assert!(matches!(
            run_camera_request(&runner, &request),
            CameraRequestOutcome::Failed(ElevateError::Os(_))
        ));
    }
    assert!(runner.calls.lock().expect("lock").is_empty());

    for request in [
        CameraPermissionRequest::Remove,
        CameraPermissionRequest::AllowVirtualCamera,
        CameraPermissionRequest::RemoveVirtualCamera,
    ] {
        assert_eq!(
            run_camera_request(&runner, &request),
            CameraRequestOutcome::Applied
        );
    }
}

#[test]
fn a_finished_permission_change_is_applied_and_its_arguments_are_passed_through() {
    let runner = FakeRunner::answering(Ok(ElevatedRun::Finished { exit_code: 0 }));

    assert_eq!(
        run_camera_request(runner.as_ref(), &CameraPermissionRequest::Remove),
        CameraRequestOutcome::Applied
    );
    assert_eq!(
        *runner.calls.lock().expect("lock"),
        vec![vec!["camera-permission".to_owned(), "remove".to_owned()]]
    );
}

#[test]
fn a_declined_or_failed_permission_change_is_classified_for_the_log() {
    let declined = FakeRunner::answering(Ok(ElevatedRun::Declined));
    let exited = FakeRunner::answering(Ok(ElevatedRun::Finished { exit_code: 3 }));
    let failed = FakeRunner::answering(Err(ElevateError::Os("boom".to_owned())));

    assert_eq!(
        run_camera_request(declined.as_ref(), &CameraPermissionRequest::AllCameras),
        CameraRequestOutcome::Declined
    );
    assert_eq!(
        run_camera_request(exited.as_ref(), &CameraPermissionRequest::AllCameras),
        CameraRequestOutcome::ExitedWith(3)
    );
    assert_eq!(
        run_camera_request(failed.as_ref(), &CameraPermissionRequest::AllCameras),
        CameraRequestOutcome::Failed(ElevateError::Os("boom".to_owned()))
    );
}

/// The cameras and the permission a fake read returns.
fn fixed_reader() -> (Vec<SystemCamera>, CameraPermission) {
    (vec![camera("a", "Webcam", true)], permission(&["a"]))
}

/// A permission change runs the runner with its arguments, then reads the cameras
/// and the permission again. The runner and the reader are fakes.
#[gpui::test]
fn a_permission_change_runs_the_runner_and_then_reads_the_cameras_again(cx: &mut TestAppContext) {
    let fake = FakeRunner::answering(Ok(ElevatedRun::Finished { exit_code: 0 }));
    let runner: Arc<dyn ElevatedRunner> = fake.clone();
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| {
            AppState::new(Sources::in_memory(
                Config::ephemeral(),
                &AssetResolver::new(),
                commands,
            ))
        });
        AppState::set_global(state, cx);
        AppState::update(cx, |state, _| {
            state.set_camera_runner(runner);
            state.set_camera_reader(fixed_reader);
        });
        AppState::request_camera_permission(cx, CameraPermissionRequest::Remove);
    });
    cx.run_until_parked();

    assert_eq!(
        *fake
            .calls
            .lock()
            .expect("the fake runner lock is not poisoned"),
        vec![vec!["camera-permission".to_owned(), "remove".to_owned()]]
    );
    cx.update(|cx| {
        let state = AppState::try_read(cx).expect("the state is set");
        assert_eq!(state.cameras(), [camera("a", "Webcam", true)].as_slice());
        assert!(state.camera_access().is_given());
    });
}

/// The camera source state a fake read returns.
fn fixed_source_reader() -> CameraSourceState {
    CameraSourceState::Installed
}

/// A permission change also reads the camera source, and the source state it
/// reports is stored for the Privacy page.
#[gpui::test]
fn a_permission_change_also_reads_the_camera_source(cx: &mut TestAppContext) {
    let runner: Arc<dyn ElevatedRunner> =
        FakeRunner::answering(Ok(ElevatedRun::Finished { exit_code: 0 }));
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| {
            AppState::new(Sources::in_memory(
                Config::ephemeral(),
                &AssetResolver::new(),
                commands,
            ))
        });
        AppState::set_global(state, cx);
        AppState::update(cx, |state, _| {
            state.set_camera_runner(runner);
            state.set_camera_reader(fixed_reader);
            state.set_camera_source_reader(fixed_source_reader);
        });
        AppState::request_camera_permission(cx, CameraPermissionRequest::Remove);
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let state = AppState::try_read(cx).expect("the state is set");
        assert_eq!(state.camera_source(), CameraSourceState::Installed);
        assert_eq!(state.placeholder_image_file(), None);
    });
}

#[test]
fn the_virtual_camera_switch_is_stored_and_reported() {
    let mut state = state();

    assert_eq!(
        state.commit_virtual_camera_enabled(true),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().privacy.virtual_camera.enabled);
    assert_eq!(
        state.commit_virtual_camera_enabled(true),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.commit_virtual_camera_enabled(false),
        [StateEvent::SettingsChanged]
    );
    assert!(!state.app_settings().privacy.virtual_camera.enabled);
}

#[test]
fn the_virtual_camera_source_is_stored_and_can_go_back_to_the_first_camera() {
    let mut state = state();

    assert_eq!(
        state.commit_virtual_camera_source(Some(chosen("a", "Webcam"))),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.virtual_camera.source,
        Some(chosen("a", "Webcam"))
    );
    assert_eq!(
        state.commit_virtual_camera_source(None),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.app_settings().privacy.virtual_camera.source, None);
}

#[test]
fn the_placeholder_is_stored_and_reported() {
    let mut state = state();

    assert_eq!(
        state.commit_camera_placeholder(CameraPlaceholder::Black),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.virtual_camera.placeholder,
        CameraPlaceholder::Black
    );
    assert_eq!(
        state.commit_camera_placeholder(CameraPlaceholder::Black),
        [StateEvent::SettingsChanged]
    );
}

#[test]
fn the_placeholder_fallback_is_stored_and_reported() {
    let mut state = state();

    assert_eq!(
        state.commit_placeholder_fallback(PlaceholderFallback::Image),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.virtual_camera.fallback,
        PlaceholderFallback::Image
    );
    assert_eq!(
        state.commit_placeholder_fallback(PlaceholderFallback::Image),
        [StateEvent::SettingsChanged]
    );
}

#[test]
fn the_placeholder_image_is_stored_and_a_missing_file_is_flagged() {
    let mut state = state();
    let present = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let missing = PathBuf::from("openlogi-no-such-placeholder-image.png");

    assert_eq!(
        state.commit_placeholder_image(Some(present.clone())),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.virtual_camera.image,
        Some(present)
    );
    assert_eq!(state.placeholder_image_file(), Some(ImageFile::Present));

    assert_eq!(
        state.commit_placeholder_image(Some(missing.clone())),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.placeholder_image_file(), Some(ImageFile::Missing));

    assert_eq!(
        state.commit_placeholder_image(None),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.app_settings().privacy.virtual_camera.image, None);
    assert_eq!(state.placeholder_image_file(), None);
}

#[test]
fn the_image_fit_is_stored_and_reported() {
    let mut state = state();

    assert_eq!(
        state.commit_image_fit(ImageFit::Whole),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.virtual_camera.fit,
        ImageFit::Whole
    );
    assert_eq!(
        state.commit_image_fit(ImageFit::Whole),
        [StateEvent::SettingsChanged]
    );
}
