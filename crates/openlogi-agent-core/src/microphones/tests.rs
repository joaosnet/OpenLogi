use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use openlogi_core::config::{ChosenMicrophone, MicrophoneTargets, PrivacySettings};
use openlogi_hook::{Microphone, MicrophoneConnection, MicrophoneError, MuteState, SessionStart};
use openlogi_ipc::NoticeKind;

use super::{
    FileMuteMemory, MicrophoneMute, MicrophoneSystem, MuteMemory, NoMuteMemory, ToggleOutcome,
    overall, targets,
};
use crate::observable::ObservableState;

/// A microphone that is connected with the given mute, or disconnected.
fn mic(id: &str, mute: Option<MuteState>, system_default: bool) -> Microphone {
    Microphone {
        id: id.to_owned(),
        name: format!("Mic {id}"),
        connection: match mute {
            Some(mute) => MicrophoneConnection::Connected { mute },
            None => MicrophoneConnection::Disconnected,
        },
        system_default,
    }
}

fn privacy(change: impl FnOnce(&mut PrivacySettings)) -> PrivacySettings {
    let mut settings = PrivacySettings::default();
    change(&mut settings);
    settings
}

/// A fake system: records every `set_mute`, and fails the id it is told to.
struct FakeMicrophones {
    mics: Mutex<Vec<Microphone>>,
    calls: Mutex<Vec<(String, MuteState)>>,
    failing: Option<String>,
}

impl FakeMicrophones {
    fn external_change(&self, id: &str, mute: MuteState) {
        for microphone in self.mics.lock().unwrap().iter_mut() {
            if microphone.id == id {
                microphone.connection = MicrophoneConnection::Connected { mute };
            }
        }
    }

    fn mute_of(&self, id: &str) -> Option<MuteState> {
        self.mics
            .lock()
            .unwrap()
            .iter()
            .find(|microphone| microphone.id == id)
            .and_then(|microphone| match microphone.connection {
                MicrophoneConnection::Connected { mute } => Some(mute),
                MicrophoneConnection::Disconnected => None,
            })
    }

    fn calls(&self) -> Vec<(String, MuteState)> {
        self.calls.lock().unwrap().clone()
    }
}

impl MicrophoneSystem for FakeMicrophones {
    fn list(&self) -> Vec<Microphone> {
        self.mics.lock().unwrap().clone()
    }

    fn set_mute(&self, id: &str, state: MuteState) -> Result<(), MicrophoneError> {
        self.calls.lock().unwrap().push((id.to_owned(), state));
        if self.failing.as_deref() == Some(id) {
            return Err(MicrophoneError::Os("refused".to_owned()));
        }
        self.external_change(id, state);
        Ok(())
    }
}

struct Rig {
    fake: Arc<FakeMicrophones>,
    memory: Arc<NoMuteMemory>,
    observable: Arc<ObservableState>,
    service: MicrophoneMute,
}

fn rig(mics: Vec<Microphone>, failing: Option<&str>) -> Rig {
    let fake = Arc::new(FakeMicrophones {
        mics: Mutex::new(mics),
        calls: Mutex::new(Vec::new()),
        failing: failing.map(str::to_owned),
    });
    let memory = Arc::new(NoMuteMemory::default());
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let service = MicrophoneMute::new(fake.clone(), memory.clone(), observable.clone());
    Rig {
        fake,
        memory,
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

fn remembered(memory: &NoMuteMemory) -> BTreeSet<String> {
    memory.load()
}

fn ids(set: &[&str]) -> BTreeSet<String> {
    set.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn all_selects_every_connected_microphone() {
    let all = vec![
        mic("a", Some(MuteState::Live), true),
        mic("b", Some(MuteState::Muted), false),
        mic("c", None, false),
    ];
    let chosen = targets(&PrivacySettings::default(), &all);
    let found: Vec<&str> = chosen.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(found, ["a", "b"]);
}

#[test]
fn system_default_selects_only_the_default() {
    let all = vec![
        mic("a", Some(MuteState::Live), true),
        mic("b", Some(MuteState::Live), false),
    ];
    let settings = privacy(|s| s.microphones = MicrophoneTargets::SystemDefault);
    let chosen = targets(&settings, &all);
    let found: Vec<&str> = chosen.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(found, ["a"]);
}

#[test]
fn chosen_selects_only_connected_chosen_ids() {
    let all = vec![
        mic("a", Some(MuteState::Live), false),
        mic("b", Some(MuteState::Live), false),
        mic("c", None, false),
    ];
    let settings = privacy(|s| {
        s.microphones = MicrophoneTargets::Chosen;
        s.chosen_microphones = vec![
            ChosenMicrophone {
                id: "b".to_owned(),
                name: "B".to_owned(),
            },
            ChosenMicrophone {
                id: "c".to_owned(),
                name: "C".to_owned(),
            },
            ChosenMicrophone {
                id: "gone".to_owned(),
                name: "Gone".to_owned(),
            },
        ];
    });
    let chosen = targets(&settings, &all);
    let found: Vec<&str> = chosen.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(found, ["b"]);
}

#[test]
fn overall_is_muted_only_when_there_are_targets_and_all_are_muted() {
    let muted = mic("a", Some(MuteState::Muted), false);
    let live = mic("b", Some(MuteState::Live), false);
    assert_eq!(overall(&[]), MuteState::Live);
    assert_eq!(overall(&[&muted]), MuteState::Muted);
    assert_eq!(overall(&[&muted, &live]), MuteState::Live);
}

#[tokio::test]
async fn a_press_mutes_the_targets_and_remembers_them() {
    let rig = rig(
        vec![
            mic("a", Some(MuteState::Live), true),
            mic("b", Some(MuteState::Live), false),
            mic("c", None, false),
        ],
        None,
    );
    assert_eq!(rig.service.toggle(), ToggleOutcome::Muted);
    assert_eq!(
        rig.fake.calls(),
        [
            ("a".to_owned(), MuteState::Muted),
            ("b".to_owned(), MuteState::Muted),
        ]
    );
    assert_eq!(remembered(&rig.memory), ids(&["a", "b"]));
    assert_eq!(shown(&rig.observable).await.len(), 1);
}

#[tokio::test]
async fn a_second_press_makes_every_target_live() {
    let rig = rig(
        vec![
            mic("a", Some(MuteState::Live), false),
            mic("b", Some(MuteState::Muted), false),
        ],
        None,
    );
    assert_eq!(rig.service.toggle(), ToggleOutcome::Muted);
    assert_eq!(rig.fake.calls(), [("a".to_owned(), MuteState::Muted)]);
    assert_eq!(remembered(&rig.memory), ids(&["a"]));
    rig.fake.calls.lock().unwrap().clear();
    assert_eq!(rig.service.toggle(), ToggleOutcome::Live);
    assert_eq!(
        rig.fake.calls(),
        [
            ("a".to_owned(), MuteState::Live),
            ("b".to_owned(), MuteState::Live)
        ]
    );
    assert!(remembered(&rig.memory).is_empty());
}

#[tokio::test]
async fn no_matching_microphone_changes_nothing_and_shows_nothing() {
    let rig = rig(vec![mic("c", None, false)], None);
    assert_eq!(rig.service.toggle(), ToggleOutcome::NoTargets);
    assert!(rig.fake.calls().is_empty());
    assert!(shown(&rig.observable).await.is_empty());
}

#[tokio::test]
async fn a_failing_microphone_posts_no_notice() {
    let rig = rig(
        vec![
            mic("a", Some(MuteState::Live), false),
            mic("b", Some(MuteState::Live), false),
        ],
        Some("b"),
    );
    assert_eq!(rig.service.toggle(), ToggleOutcome::Failed);
    assert!(shown(&rig.observable).await.is_empty());
    assert_eq!(remembered(&rig.memory), ids(&["a"]));
}

#[tokio::test]
async fn notices_off_mutes_without_a_notice() {
    let rig = rig(vec![mic("a", Some(MuteState::Live), false)], None);
    rig.service.configure(privacy(|s| s.notices = false), None);
    assert_eq!(rig.service.toggle(), ToggleOutcome::Muted);
    assert_eq!(rig.fake.mute_of("a"), Some(MuteState::Muted));
    assert!(shown(&rig.observable).await.is_empty());
    assert!(!rig.service.holds_notice());
}

#[tokio::test]
async fn keep_notice_holds_the_muted_notice_until_the_microphones_go_live() {
    let rig = rig(vec![mic("a", Some(MuteState::Live), false)], None);
    rig.service
        .configure(privacy(|s| s.keep_notice = true), None);
    rig.service.toggle();
    assert!(rig.service.holds_notice());

    rig.fake.external_change("a", MuteState::Live);
    rig.service.check_held();
    assert!(!rig.service.holds_notice());
    assert!(shown(&rig.observable).await.is_empty());
}

#[tokio::test]
async fn check_held_does_nothing_when_no_notice_is_held() {
    let rig = rig(vec![mic("a", Some(MuteState::Live), false)], None);
    rig.service.check_held();
    assert!(rig.fake.calls().is_empty());
    assert!(!rig.service.holds_notice());
}

#[tokio::test]
async fn turning_notices_off_clears_a_held_notice() {
    let rig = rig(vec![mic("a", Some(MuteState::Live), false)], None);
    rig.service
        .configure(privacy(|s| s.keep_notice = true), None);
    rig.service.toggle();
    assert!(rig.service.holds_notice());

    rig.service
        .configure(privacy(|s| s.keep_notice = false), None);
    assert!(!rig.service.holds_notice());
    assert!(shown(&rig.observable).await.is_empty());
}

#[tokio::test]
async fn a_new_session_unmutes_remembered_microphones_when_asked() {
    let rig = rig(vec![mic("a", Some(MuteState::Muted), false)], None);
    rig.memory.save(&ids(&["a"]));
    rig.service
        .configure(privacy(|s| s.keep_after_restart = false), None);
    rig.service.session_started(SessionStart::New);
    assert_eq!(rig.fake.mute_of("a"), Some(MuteState::Live));
    assert!(remembered(&rig.memory).is_empty());
}

#[tokio::test]
async fn a_continued_session_keeps_the_mutes() {
    let rig = rig(vec![mic("a", Some(MuteState::Muted), false)], None);
    rig.memory.save(&ids(&["a"]));
    rig.service
        .configure(privacy(|s| s.keep_after_restart = false), None);
    rig.service.session_started(SessionStart::Continued);
    assert!(rig.fake.calls().is_empty());
    assert_eq!(remembered(&rig.memory), ids(&["a"]));
}

#[tokio::test]
async fn a_session_with_everything_still_muted_holds_the_notice() {
    let rig = rig(vec![mic("a", Some(MuteState::Muted), false)], None);
    rig.service
        .configure(privacy(|s| s.keep_notice = true), None);
    rig.service.session_started(SessionStart::Continued);
    assert!(rig.service.holds_notice());
    assert_eq!(shown(&rig.observable).await.len(), 1);
}

#[tokio::test]
async fn a_new_session_keeps_the_mutes_when_keep_after_restart_is_on() {
    let rig = rig(vec![mic("a", Some(MuteState::Muted), false)], None);
    rig.memory.save(&ids(&["a"]));
    rig.service
        .configure(privacy(|s| s.keep_after_restart = true), None);
    rig.service.session_started(SessionStart::New);
    assert!(rig.fake.calls().is_empty());
    assert_eq!(remembered(&rig.memory), ids(&["a"]));
}

#[tokio::test]
async fn a_new_session_leaves_alone_microphones_it_did_not_mute() {
    let rig = rig(
        vec![
            mic("a", Some(MuteState::Muted), false),
            mic("b", Some(MuteState::Muted), false),
        ],
        None,
    );
    rig.memory.save(&ids(&["a"]));
    rig.service
        .configure(privacy(|s| s.keep_after_restart = false), None);
    rig.service.session_started(SessionStart::New);
    assert_eq!(rig.fake.calls(), [("a".to_owned(), MuteState::Live)]);
    assert_eq!(rig.fake.mute_of("b"), Some(MuteState::Muted));
    assert!(remembered(&rig.memory).is_empty());
}

#[tokio::test]
async fn a_new_session_forgets_a_remembered_microphone_that_is_disconnected() {
    let rig = rig(vec![mic("c", None, false)], None);
    rig.memory.save(&ids(&["c"]));
    rig.service
        .configure(privacy(|s| s.keep_after_restart = false), None);
    rig.service.session_started(SessionStart::New);
    assert!(rig.fake.calls().is_empty());
    assert!(remembered(&rig.memory).is_empty());
}

#[tokio::test]
async fn a_failed_unmute_keeps_that_microphone_remembered() {
    let rig = rig(
        vec![
            mic("a", Some(MuteState::Muted), false),
            mic("b", Some(MuteState::Muted), false),
        ],
        Some("b"),
    );
    rig.memory.save(&ids(&["a", "b"]));
    assert_eq!(rig.service.toggle(), ToggleOutcome::Failed);
    assert_eq!(remembered(&rig.memory), ids(&["b"]));
    assert!(shown(&rig.observable).await.is_empty());
}

#[test]
fn file_memory_round_trips_and_a_missing_file_is_empty() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let memory = FileMuteMemory::new(dir.path().join("state").join("muted.txt"));
    assert!(memory.load().is_empty());
    memory.save(&ids(&["mic-one", "mic-two"]));
    assert_eq!(memory.load(), ids(&["mic-one", "mic-two"]));
    memory.save(&BTreeSet::new());
    assert!(memory.load().is_empty());
}
