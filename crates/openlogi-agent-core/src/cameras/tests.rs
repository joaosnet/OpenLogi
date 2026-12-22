use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openlogi_core::config::{CameraTargets, ChosenCamera, PrivacySettings};
use openlogi_hook::{CameraConnection, CameraError, CameraPower, SessionStart, SystemCamera};
use openlogi_ipc::NoticeKind;

use super::{
    CameraSwitch, CameraSystem, CameraUser, NoCameras, Patience, SwitchOutcome, camera_targets,
    cameras_overall,
};
use crate::observable::ObservableState;
use crate::privacy::Voice;
use crate::remembered::{FileRememberedIds, NoRememberedIds, RememberedIds};

/// A camera that is connected with the given power, or disconnected.
fn cam(id: &str, power: Option<CameraPower>) -> SystemCamera {
    SystemCamera {
        id: id.to_owned(),
        name: format!("Cam {id}"),
        connection: match power {
            Some(power) => CameraConnection::Connected { power },
            None => CameraConnection::Disconnected,
        },
    }
}

/// A fake system: a request sets the camera's power, and fails the id it is told to.
struct FakeCameras {
    cameras: Mutex<Vec<SystemCamera>>,
    failing: Option<String>,
}

impl FakeCameras {
    fn power_of(&self, id: &str) -> Option<CameraPower> {
        self.cameras
            .lock()
            .unwrap()
            .iter()
            .find(|camera| camera.id == id)
            .and_then(|camera| match camera.connection {
                CameraConnection::Connected { power } => Some(power),
                CameraConnection::Disconnected => None,
            })
    }
}

impl CameraSystem for FakeCameras {
    fn list(&self) -> Vec<SystemCamera> {
        self.cameras.lock().unwrap().clone()
    }

    fn request(&self, id: &str, power: CameraPower) -> Result<(), CameraError> {
        if self.failing.as_deref() == Some(id) {
            return Err(CameraError::NotAllowed);
        }
        for camera in self.cameras.lock().unwrap().iter_mut() {
            if camera.id == id {
                camera.connection = CameraConnection::Connected { power };
            }
        }
        Ok(())
    }
}

/// Patience that never sleeps, so the tests stay fast.
fn quick() -> Patience {
    Patience {
        step: Duration::ZERO,
        tries: 3,
    }
}

struct Rig {
    fake: Arc<FakeCameras>,
    observable: Arc<ObservableState>,
    service: CameraSwitch,
}

fn rig(cameras: Vec<SystemCamera>, failing: Option<&str>) -> Rig {
    let fake = Arc::new(FakeCameras {
        cameras: Mutex::new(cameras),
        failing: failing.map(str::to_owned),
    });
    let memory = Arc::new(NoRememberedIds::default());
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let service = CameraSwitch::new(fake.clone(), memory, observable.clone(), quick());
    Rig {
        fake,
        observable,
        service,
    }
}

async fn shown(observable: &ObservableState) -> Vec<NoticeKind> {
    observable
        .notices()
        .observe(0)
        .await
        .notices
        .into_iter()
        .map(|notice| notice.kind)
        .collect()
}

fn ids(set: &[&str]) -> BTreeSet<String> {
    set.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn all_selects_connected_cameras_and_skips_disconnected_ones() {
    let all = vec![
        cam("a", Some(CameraPower::On)),
        cam("b", None),
        cam("c", Some(CameraPower::Off)),
    ];
    let found: Vec<&str> = camera_targets(&PrivacySettings::default(), &all)
        .iter()
        .map(|camera| camera.id.as_str())
        .collect();
    assert_eq!(found, vec!["a", "c"]);
}

#[test]
fn chosen_selects_only_the_listed_cameras() {
    let settings = PrivacySettings {
        cameras: CameraTargets::Chosen,
        chosen_cameras: vec![ChosenCamera {
            id: "c".to_owned(),
            name: "Cam c".to_owned(),
        }],
        ..PrivacySettings::default()
    };
    let all = vec![
        cam("a", Some(CameraPower::On)),
        cam("c", Some(CameraPower::On)),
    ];
    let found: Vec<&str> = camera_targets(&settings, &all)
        .iter()
        .map(|camera| camera.id.as_str())
        .collect();
    assert_eq!(found, vec!["c"]);
}

#[test]
fn the_cameras_are_off_only_when_every_target_is_off() {
    let all = [
        cam("a", Some(CameraPower::Off)),
        cam("b", Some(CameraPower::On)),
    ];
    let refs: Vec<&SystemCamera> = all.iter().collect();
    assert_eq!(cameras_overall(&refs), CameraPower::On);
    assert_eq!(cameras_overall(&refs[..1]), CameraPower::Off);
    assert_eq!(cameras_overall(&[]), CameraPower::On);
}

#[test]
fn a_press_turns_the_cameras_off_then_on() {
    let rig = rig(
        vec![
            cam("a", Some(CameraPower::On)),
            cam("b", Some(CameraPower::On)),
        ],
        None,
    );
    assert_eq!(rig.service.toggle(), SwitchOutcome::Off);
    assert_eq!(rig.fake.power_of("a"), Some(CameraPower::Off));
    assert_eq!(rig.fake.power_of("b"), Some(CameraPower::Off));
    assert_eq!(rig.service.toggle(), SwitchOutcome::On);
    assert_eq!(rig.fake.power_of("a"), Some(CameraPower::On));
}

#[test]
fn no_cameras_means_no_targets() {
    let service = CameraSwitch::new(
        Arc::new(NoCameras),
        Arc::new(NoRememberedIds::default()),
        Arc::new(ObservableState::new("test".to_owned())),
        quick(),
    );
    assert_eq!(service.toggle(), SwitchOutcome::NoTargets);
}

#[test]
fn a_camera_that_refuses_leaves_it_as_it_was_and_fails() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], Some("a"));
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Own),
        SwitchOutcome::Failed
    );
    assert_eq!(rig.fake.power_of("a"), Some(CameraPower::On));
}

#[tokio::test]
async fn a_refused_switch_posts_the_failure_notice() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], Some("a"));
    rig.service.switch(Some(CameraPower::Off), Voice::Own);
    assert_eq!(
        shown(&rig.observable).await,
        vec![NoticeKind::CameraNotOff {
            cameras: vec!["Cam a".to_owned()],
        }]
    );
}

#[tokio::test]
async fn a_failed_off_switch_remembers_only_the_camera_that_turned_off() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let memory: Arc<dyn RememberedIds> =
        Arc::new(FileRememberedIds::new(dir.path().join("cameras-off.txt")));
    let fake = Arc::new(FakeCameras {
        cameras: Mutex::new(vec![
            cam("a", Some(CameraPower::On)),
            cam("b", Some(CameraPower::On)),
        ]),
        failing: Some("b".to_owned()),
    });
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let service = CameraSwitch::new(fake.clone(), memory.clone(), observable.clone(), quick());
    assert_eq!(
        service.switch(Some(CameraPower::Off), Voice::Own),
        SwitchOutcome::Failed
    );
    assert_eq!(fake.power_of("a"), Some(CameraPower::Off));
    assert_eq!(fake.power_of("b"), Some(CameraPower::On));
    assert_eq!(memory.load(), ids(&["a"]));
    assert_eq!(
        shown(&observable).await,
        vec![NoticeKind::CameraNotOff {
            cameras: vec!["Cam b".to_owned()],
        }]
    );
}

#[tokio::test]
async fn a_failed_on_switch_forgets_only_the_camera_that_turned_on() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let memory: Arc<dyn RememberedIds> =
        Arc::new(FileRememberedIds::new(dir.path().join("cameras-off.txt")));
    memory.save(&ids(&["a", "b"]));
    let fake = Arc::new(FakeCameras {
        cameras: Mutex::new(vec![
            cam("a", Some(CameraPower::Off)),
            cam("b", Some(CameraPower::Off)),
        ]),
        failing: Some("b".to_owned()),
    });
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let service = CameraSwitch::new(fake.clone(), memory.clone(), observable.clone(), quick());
    assert_eq!(
        service.switch(Some(CameraPower::On), Voice::Own),
        SwitchOutcome::Failed
    );
    assert_eq!(fake.power_of("a"), Some(CameraPower::On));
    assert_eq!(fake.power_of("b"), Some(CameraPower::Off));
    assert_eq!(memory.load(), ids(&["b"]));
    assert_eq!(
        shown(&observable).await,
        vec![NoticeKind::CameraNotOn {
            cameras: vec!["Cam b".to_owned()],
        }]
    );
}

#[tokio::test]
async fn an_own_switch_posts_the_cameras_off_notice() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], None);
    rig.service.switch(Some(CameraPower::Off), Voice::Own);
    assert_eq!(
        shown(&rig.observable).await,
        vec![NoticeKind::CamerasOff {
            cameras: vec!["Cam a".to_owned()],
        }]
    );
}

#[tokio::test]
async fn a_quiet_switch_posts_no_timed_notice() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], None);
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Quiet),
        SwitchOutcome::Off
    );
    assert!(shown(&rig.observable).await.is_empty());
}

#[test]
fn a_camera_turned_off_is_remembered_and_turned_on_at_a_new_session() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let memory: Arc<dyn RememberedIds> =
        Arc::new(FileRememberedIds::new(dir.path().join("cameras-off.txt")));
    let fake = Arc::new(FakeCameras {
        cameras: Mutex::new(vec![
            cam("a", Some(CameraPower::On)),
            cam("b", Some(CameraPower::On)),
        ]),
        failing: None,
    });
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let service = CameraSwitch::new(fake.clone(), memory.clone(), observable, quick());
    assert_eq!(
        service.switch(Some(CameraPower::Off), Voice::Quiet),
        SwitchOutcome::Off
    );
    assert_eq!(memory.load(), ids(&["a", "b"]));

    service.configure(
        PrivacySettings {
            keep_after_restart: false,
            ..PrivacySettings::default()
        },
        None,
    );
    service.session_started(SessionStart::New);
    assert_eq!(fake.power_of("a"), Some(CameraPower::On));
    assert_eq!(fake.power_of("b"), Some(CameraPower::On));
    assert!(memory.load().is_empty());
}

/// A camera user that records each hold and resume, and the camera power it saw at hold time.
struct FakeUser {
    cameras: Arc<FakeCameras>,
    log: Mutex<Vec<String>>,
}

impl CameraUser for FakeUser {
    fn hold(&self) {
        let power = self.cameras.power_of("a");
        self.log.lock().unwrap().push(format!("hold {power:?}"));
    }

    fn resume(&self) {
        self.log.lock().unwrap().push("resume".to_owned());
    }
}

fn user_for(rig: &Rig) -> Arc<FakeUser> {
    let user = Arc::new(FakeUser {
        cameras: rig.fake.clone(),
        log: Mutex::new(Vec::new()),
    });
    rig.service.set_camera_user(user.clone());
    user
}

fn calls(user: &FakeUser) -> Vec<String> {
    user.log.lock().unwrap().clone()
}

#[test]
fn turning_the_cameras_off_holds_the_user_before_the_first_request() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], None);
    let user = user_for(&rig);
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Quiet),
        SwitchOutcome::Off
    );
    assert_eq!(calls(&user), vec!["hold Some(On)".to_owned()]);
}

#[test]
fn a_failed_off_switch_with_every_camera_still_on_resumes_the_user() {
    let rig = rig(vec![cam("a", Some(CameraPower::On))], Some("a"));
    let user = user_for(&rig);
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Own),
        SwitchOutcome::Failed
    );
    assert_eq!(
        calls(&user),
        vec!["hold Some(On)".to_owned(), "resume".to_owned()]
    );
}

#[test]
fn a_failed_off_switch_that_turned_a_camera_off_does_not_resume_the_user() {
    let rig = rig(
        vec![
            cam("a", Some(CameraPower::On)),
            cam("b", Some(CameraPower::On)),
        ],
        Some("b"),
    );
    let user = user_for(&rig);
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Own),
        SwitchOutcome::Failed
    );
    assert_eq!(calls(&user), vec!["hold Some(On)".to_owned()]);
}

#[test]
fn turning_the_cameras_on_resumes_the_user() {
    let rig = rig(vec![cam("a", Some(CameraPower::Off))], None);
    let user = user_for(&rig);
    assert_eq!(
        rig.service.switch(Some(CameraPower::On), Voice::Own),
        SwitchOutcome::On
    );
    assert_eq!(calls(&user), vec!["resume".to_owned()]);
}

#[test]
fn no_targets_means_no_hold_and_no_resume() {
    let rig = rig(Vec::new(), None);
    let user = user_for(&rig);
    assert_eq!(
        rig.service.switch(Some(CameraPower::Off), Voice::Own),
        SwitchOutcome::NoTargets
    );
    assert!(calls(&user).is_empty());
}
