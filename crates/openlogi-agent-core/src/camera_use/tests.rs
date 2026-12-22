use std::path::PathBuf;
use std::sync::Arc;

use openlogi_core::config::PrivacySettings;
use openlogi_ipc::{CameraUse, CameraUseEnd, NoticeKind};

use super::{CameraUseLog, CameraUser, CameraUses, KEPT, SAME_USE_SECONDS};
use crate::observable::ObservableState;

fn user(process_id: u32, program: &str) -> CameraUser {
    CameraUser {
        process_id,
        program: Some(PathBuf::from(format!("{program}.exe"))),
        camera_id: "cam".to_owned(),
        camera: "Webcam".to_owned(),
    }
}

fn unnamed(process_id: u32) -> CameraUser {
    CameraUser {
        program: None,
        ..user(process_id, "")
    }
}

fn recorded(program: Option<&str>, started: u64, ended: CameraUseEnd) -> CameraUse {
    CameraUse {
        program: program.map(str::to_owned),
        camera: "Webcam".to_owned(),
        started,
        ended,
    }
}

fn log(file: Option<PathBuf>, settings: PrivacySettings) -> CameraUseLog {
    let log = CameraUseLog::new(file, Arc::new(ObservableState::new("test".to_owned())));
    log.configure(settings, None);
    log
}

fn watching() -> PrivacySettings {
    PrivacySettings {
        camera_use: true,
        ..PrivacySettings::default()
    }
}

fn notices(log: &CameraUseLog) -> Vec<NoticeKind> {
    futures_lite::future::block_on(log.observable.notices().observe(0))
        .notices
        .into_iter()
        .map(|notice| notice.kind)
        .collect()
}

#[test]
fn a_use_starts_once_and_ends_when_the_program_is_gone() {
    let mut uses = CameraUses::default();
    let started = uses.report(&[user(1, "Zoom")], 100);
    assert_eq!(started, [recorded(Some("Zoom"), 100, CameraUseEnd::InUse)]);
    assert!(uses.report(&[user(1, "Zoom")], 110).is_empty());
    assert!(uses.report(&[], 120).is_empty());
    assert_eq!(
        uses.recorded(),
        [recorded(Some("Zoom"), 100, CameraUseEnd::At(120))]
    );
}

#[test]
fn one_photo_that_starts_and_ends_in_the_same_second_is_recorded() {
    let mut uses = CameraUses::default();
    uses.report(&[user(1, "Photo")], 100);
    uses.report(&[], 100);
    assert_eq!(
        uses.recorded(),
        [recorded(Some("Photo"), 100, CameraUseEnd::At(100))]
    );
}

#[test]
fn a_quick_restart_continues_the_use_and_a_later_one_is_new() {
    let mut uses = CameraUses::default();
    uses.report(&[user(1, "Zoom")], 100);
    uses.report(&[], 110);
    assert!(
        uses.report(&[user(2, "Zoom")], 110 + SAME_USE_SECONDS)
            .is_empty()
    );
    assert_eq!(
        uses.recorded(),
        [recorded(Some("Zoom"), 100, CameraUseEnd::InUse)]
    );
    uses.report(&[], 200);
    let later = 200 + SAME_USE_SECONDS + 1;
    assert_eq!(uses.report(&[user(2, "Zoom")], later).len(), 1);
    assert_eq!(uses.recorded().len(), 2);
}

#[test]
fn processes_of_one_program_are_one_use() {
    let mut uses = CameraUses::default();
    let started = uses.report(&[user(1, "chrome"), user(2, "chrome")], 100);
    assert_eq!(started.len(), 1);
    assert!(uses.report(&[user(2, "chrome")], 110).is_empty());
    assert_eq!(
        uses.recorded(),
        [recorded(Some("chrome"), 100, CameraUseEnd::InUse)]
    );
}

#[test]
fn unnamed_programs_are_told_apart() {
    let mut uses = CameraUses::default();
    assert_eq!(uses.report(&[unnamed(1), unnamed(2)], 100).len(), 2);
}

#[test]
fn one_program_on_two_cameras_is_two_uses() {
    let mut uses = CameraUses::default();
    let other = CameraUser {
        camera_id: "other".to_owned(),
        ..user(1, "Zoom")
    };
    assert_eq!(uses.report(&[user(1, "Zoom"), other], 100).len(), 2);
}

#[test]
fn the_oldest_finished_uses_go_first() {
    let mut uses = CameraUses::default();
    uses.report(&[user(0, "Open")], 0);
    for index in 1..=u32::try_from(KEPT).expect("a small number") {
        let name = format!("P{index}");
        uses.report(&[user(0, "Open"), user(index, &name)], u64::from(index));
    }
    let kept = uses.recorded();
    assert_eq!(kept.len(), KEPT);
    assert!(
        kept.iter()
            .any(|kept| kept.program.as_deref() == Some("Open"))
    );
    assert!(
        !kept
            .iter()
            .any(|kept| kept.program.as_deref() == Some("P1"))
    );
}

#[test]
fn clearing_keeps_the_uses_still_going_on() {
    let log = log(None, watching());
    log.report(&[user(1, "Zoom")], 100);
    log.report(&[user(2, "Teams")], 110);
    assert_eq!(
        log.clear(),
        [recorded(Some("Teams"), 110, CameraUseEnd::InUse)]
    );
    assert_eq!(log.uses().len(), 1);
}

#[test]
fn a_started_use_posts_one_notice() {
    let log = log(None, watching());
    log.report(&[user(1, "Zoom")], 100);
    log.report(&[user(1, "Zoom")], 101);
    assert_eq!(
        notices(&log),
        [NoticeKind::CameraInUse {
            program: Some("Zoom".to_owned()),
            camera: "Webcam".to_owned(),
        }]
    );
}

#[test]
fn without_notices_the_use_is_still_recorded() {
    let log = log(
        None,
        PrivacySettings {
            notices: false,
            ..watching()
        },
    );
    log.report(&[user(1, "Zoom")], 100);
    assert!(notices(&log).is_empty());
    assert_eq!(log.uses().len(), 1);
}

#[test]
fn nothing_is_recorded_while_the_setting_is_off() {
    let log = log(None, PrivacySettings::default());
    assert!(!log.enabled());
    log.report(&[user(1, "Zoom")], 100);
    assert!(log.uses().is_empty());
    assert!(notices(&log).is_empty());
}

#[test]
fn turning_the_setting_off_leaves_the_end_unknown() {
    let log = log(None, watching());
    log.report(&[user(1, "Zoom")], 100);
    log.configure(PrivacySettings::default(), None);
    assert_eq!(
        log.uses(),
        [recorded(Some("Zoom"), 100, CameraUseEnd::Unknown)]
    );
}

#[test]
fn the_list_survives_a_restart_without_the_open_end() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("state").join("camera-use.json");
    let first = log(Some(file.clone()), watching());
    first.report(&[user(1, "Zoom")], 100);
    first.report(&[user(2, "Teams")], 110);
    drop(first);

    let second = log(Some(file.clone()), watching());
    let earlier = [
        recorded(Some("Teams"), 110, CameraUseEnd::Unknown),
        recorded(Some("Zoom"), 100, CameraUseEnd::At(110)),
    ];
    assert_eq!(second.uses(), earlier);
    second.report(&[user(2, "Teams")], 111);
    assert_eq!(
        second.uses().len(),
        3,
        "an earlier run's use never continues"
    );
    second.report(&[], 112);
    second.clear();
    assert!(log(Some(file), watching()).uses().is_empty());
}

#[test]
fn a_damaged_file_is_an_empty_list() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("camera-use.json");
    std::fs::write(&file, "not json").expect("write the damaged file");
    assert!(log(Some(file), watching()).uses().is_empty());
}
