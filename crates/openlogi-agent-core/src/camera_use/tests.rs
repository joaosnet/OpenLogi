use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::PrivacySettings;
use openlogi_ipc::{CameraUse, CameraUseEnd, CameraWatch, NoticeKind};

use super::{CameraUseLog, CameraUser, CameraUses, KEPT, Monitor, SAME_USE_SECONDS};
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

/// A report from monitor `number`, started for the setting as it is now.
fn report(log: &CameraUseLog, number: u64, users: &[CameraUser], now: u64) {
    let monitor = Monitor {
        revision: log.watch_setting().revision,
        number,
    };
    log.report(monitor, users, now);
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
    report(&log, 1, &[user(1, "Zoom")], 100);
    report(&log, 1, &[user(2, "Teams")], 110);
    assert_eq!(
        log.clear().expect("nothing to write").uses,
        [recorded(Some("Teams"), 110, CameraUseEnd::InUse)]
    );
    assert_eq!(log.uses().uses.len(), 1);
}

#[test]
fn a_started_use_posts_one_notice() {
    let log = log(None, watching());
    report(&log, 1, &[user(1, "Zoom")], 100);
    report(&log, 1, &[user(1, "Zoom")], 101);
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
    report(&log, 1, &[user(1, "Zoom")], 100);
    assert!(notices(&log).is_empty());
    assert_eq!(log.uses().uses.len(), 1);
}

#[test]
fn nothing_is_recorded_while_the_setting_is_off() {
    let log = log(None, PrivacySettings::default());
    assert!(!log.watch_setting().enabled);
    assert_eq!(log.uses().watch, CameraWatch::Off);
    report(&log, 1, &[user(1, "Zoom")], 100);
    assert!(log.uses().uses.is_empty());
    assert!(notices(&log).is_empty());
}

#[test]
fn turning_the_setting_off_leaves_the_end_unknown() {
    let log = log(None, watching());
    report(&log, 1, &[user(1, "Zoom")], 100);
    log.configure(PrivacySettings::default(), None);
    assert_eq!(
        log.uses().uses,
        [recorded(Some("Zoom"), 100, CameraUseEnd::Unknown)]
    );
}

#[test]
fn the_list_survives_a_restart_without_the_open_end() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("state").join("camera-use.json");
    let first = log(Some(file.clone()), watching());
    report(&first, 1, &[user(1, "Zoom")], 100);
    report(&first, 1, &[user(2, "Teams")], 110);
    drop(first);

    let second = log(Some(file.clone()), watching());
    let earlier = [
        recorded(Some("Teams"), 110, CameraUseEnd::Unknown),
        recorded(Some("Zoom"), 100, CameraUseEnd::At(110)),
    ];
    assert_eq!(second.uses().uses, earlier);
    report(&second, 1, &[user(2, "Teams")], 111);
    assert_eq!(
        second.uses().uses.len(),
        3,
        "an earlier run's use never continues"
    );
    report(&second, 1, &[], 112);
    second.clear().expect("the file can be replaced");
    assert!(log(Some(file), watching()).uses().uses.is_empty());
}

#[test]
fn a_damaged_file_is_an_empty_list() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("camera-use.json");
    std::fs::write(&file, "not json").expect("write the damaged file");
    assert!(log(Some(file), watching()).uses().uses.is_empty());
}

#[test]
fn two_photos_two_seconds_apart_are_two_uses_with_two_notices() {
    let log = log(None, watching());
    for (users, now) in [
        (vec![user(1, "Photo")], 100),
        (Vec::new(), 100),
        (vec![user(1, "Photo")], 102),
        (Vec::new(), 102),
    ] {
        report(&log, 1, &users, now);
    }
    assert_eq!(
        log.uses().uses,
        [
            recorded(Some("Photo"), 102, CameraUseEnd::At(102)),
            recorded(Some("Photo"), 100, CameraUseEnd::At(100)),
        ]
    );
    assert_eq!(notices(&log).len(), 2);
}

#[test]
fn programs_with_one_file_name_in_two_folders_are_two_uses() {
    let log = log(None, watching());
    let known = user(1, "good/Zoom");
    let other = user(2, "other/Zoom");
    report(&log, 1, std::slice::from_ref(&known), 100);
    report(&log, 1, &[known, other], 110);
    assert_eq!(log.uses().uses.len(), 2);
    assert_eq!(notices(&log).len(), 2);
    assert!(
        log.uses()
            .uses
            .iter()
            .all(|used| used.program.as_deref() == Some("Zoom")),
        "the list shows the name, not the folder"
    );
}

#[test]
fn a_new_monitor_continues_the_use_and_silences_the_old_one() {
    let log = log(None, watching());
    report(&log, 1, &[user(1, "Zoom")], 100);
    report(&log, 2, &[], 400);
    report(&log, 2, &[user(1, "Zoom")], 400);
    assert_eq!(
        log.uses().uses,
        [recorded(Some("Zoom"), 100, CameraUseEnd::InUse)]
    );
    report(&log, 2, &[], 410);
    report(&log, 1, &[user(1, "Zoom")], 410);
    assert_eq!(
        log.uses().uses,
        [recorded(Some("Zoom"), 100, CameraUseEnd::At(410))],
        "a late report must not open the use again"
    );
    assert_eq!(notices(&log).len(), 1);
}

#[test]
fn turning_the_setting_off_and_on_records_the_current_use_again() {
    let log = log(None, watching());
    let before = log.watch_setting();
    report(&log, 1, &[user(1, "Zoom")], 100);
    log.configure(PrivacySettings::default(), None);
    log.configure(watching(), None);
    let after = log.wait_for_switch(before.revision, Duration::ZERO);
    assert!(after.enabled);
    assert_ne!(after.revision, before.revision);
    report(&log, 2, &[user(1, "Zoom")], 101);
    assert_eq!(
        log.uses().uses,
        [
            recorded(Some("Zoom"), 101, CameraUseEnd::InUse),
            recorded(Some("Zoom"), 100, CameraUseEnd::Unknown),
        ]
    );
}

#[test]
fn a_late_report_from_before_the_setting_went_off_is_ignored() {
    let log = log(None, watching());
    let old = Monitor {
        revision: log.watch_setting().revision,
        number: 1,
    };
    log.report(old, &[user(1, "Zoom")], 100);
    log.configure(PrivacySettings::default(), None);
    log.configure(watching(), None);
    let before = log.uses();
    // Before the new monitor reports, and after.
    log.report(old, &[user(1, "Zoom")], 101);
    assert_eq!(log.uses(), before);
    report(&log, 2, &[user(2, "Teams")], 102);
    let current = log.uses();
    log.report(old, &[], 103);
    assert_eq!(log.uses(), current);
    assert_eq!(notices(&log).len(), 2);
}

#[test]
fn turning_the_setting_on_wakes_the_watcher() {
    let log = Arc::new(log(None, PrivacySettings::default()));
    let waiting = Arc::clone(&log);
    let revision = log.watch_setting().revision;
    let watcher =
        std::thread::spawn(move || waiting.wait_for_switch(revision, Duration::from_secs(60)));
    log.configure(watching(), None);
    assert!(watcher.join().expect("the watcher returns").enabled);
}

#[test]
fn the_report_says_whether_uses_are_seen() {
    let log = log(None, watching());
    let revision = log.watch_setting().revision;
    assert_eq!(log.uses().watch, CameraWatch::Starting);
    log.set_watched(revision, true);
    assert_eq!(log.uses().watch, CameraWatch::Watching);
    log.set_watched(revision, false);
    assert_eq!(log.uses().watch, CameraWatch::Unavailable);
    log.configure(PrivacySettings::default(), None);
    log.set_watched(revision, true);
    assert_eq!(log.uses().watch, CameraWatch::Off);
}

#[test]
fn a_list_that_cannot_be_written_is_not_cleared() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let file = dir.path().join("camera-use.json");
    let log = log(Some(file.clone()), watching());
    report(&log, 1, &[user(1, "Zoom")], 100);
    report(&log, 1, &[], 110);
    let before = log.uses();
    // A folder in the file's place cannot be replaced by a file.
    std::fs::remove_file(&file).expect("remove the list");
    std::fs::create_dir(&file).expect("block the list");
    std::fs::write(file.join("inside"), "").expect("fill the folder");
    log.clear().unwrap_err();
    assert_eq!(log.uses(), before);
    assert!(!file.with_extension("tmp").exists());
}
