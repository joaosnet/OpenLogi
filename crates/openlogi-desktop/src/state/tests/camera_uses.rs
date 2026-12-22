//! The camera use list: asked of the agent, and stored only as the agent answers.

use openlogi_core::config::Config;
use openlogi_ipc::{CameraUse, CameraUseEnd, CameraUseReport, CameraUsesNotCleared, CameraWatch};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::services::assets::AssetResolver;
use crate::services::ipc::Command;
use crate::state::{AppState, CameraUseList, Sources, StateEvent};

fn state() -> (AppState, UnboundedReceiver<Command>) {
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources::in_memory(
        Config::ephemeral(),
        &AssetResolver::new(),
        commands,
    ));
    while sent.try_recv().is_ok() {}
    (state, sent)
}

fn report() -> CameraUseReport {
    CameraUseReport {
        watch: CameraWatch::Watching,
        uses: vec![CameraUse {
            program: Some("Zoom".to_owned()),
            camera: "Webcam".to_owned(),
            started: 1,
            ended: CameraUseEnd::At(2),
        }],
    }
}

#[test]
fn the_list_changes_only_when_the_agent_answers() {
    let (mut state, mut sent) = state();
    assert_eq!(state.read_camera_uses(), []);
    assert!(matches!(sent.try_recv(), Ok(Command::ReadCameraUses(_))));
    assert_eq!(
        state.set_camera_uses(Some(report())),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.set_camera_uses(Some(report())), []);

    assert_eq!(state.clear_camera_uses(), []);
    assert!(matches!(sent.try_recv(), Ok(Command::ClearCameraUses(_))));
    assert_eq!(state.camera_uses().uses(), report().uses);
}

#[test]
fn a_refused_clear_keeps_the_list_and_says_so_until_the_next_attempt() {
    let (mut state, _sent) = state();
    let _ = state.set_camera_uses(Some(report()));
    assert_eq!(
        state.finish_camera_uses_clear(Err(CameraUsesNotCleared)),
        [StateEvent::SettingsChanged]
    );
    let _ = state.set_camera_uses(Some(report()));
    assert!(state.camera_uses().clear_failed);
    assert_eq!(state.camera_uses().uses(), report().uses);

    let _ = state.clear_camera_uses();
    assert!(!state.camera_uses().clear_failed);
}

#[test]
fn without_an_agent_no_old_use_stays_listed() {
    let (mut state, _sent) = state();
    let _ = state.set_camera_uses(Some(report()));
    assert_eq!(state.set_camera_uses(None), [StateEvent::SettingsChanged]);
    assert_eq!(state.camera_uses().list, CameraUseList::Unavailable);
    assert!(state.camera_uses().uses().is_empty());
}
