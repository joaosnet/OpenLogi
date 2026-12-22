//! The camera use list: asked of the agent, and stored only as the agent answers.

use openlogi_core::config::Config;
use openlogi_ipc::{CameraUse, CameraUseEnd};

use crate::services::assets::AssetResolver;
use crate::services::ipc::Command;
use crate::state::{AppState, Sources, StateEvent};

#[test]
fn the_list_changes_only_when_the_agent_answers() {
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(
        Config::ephemeral(),
        &AssetResolver::new(),
        commands,
    ));
    while sent.try_recv().is_ok() {}

    assert_eq!(state.read_camera_uses(), []);
    assert!(matches!(sent.try_recv(), Ok(Command::ReadCameraUses(_))));

    let uses = vec![CameraUse {
        program: Some("Zoom".to_owned()),
        camera: "Webcam".to_owned(),
        started: 1,
        ended: CameraUseEnd::At(2),
    }];
    assert_eq!(
        state.set_camera_uses(uses.clone()),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.set_camera_uses(uses.clone()), []);

    assert_eq!(state.clear_camera_uses(), []);
    assert!(matches!(sent.try_recv(), Ok(Command::ClearCameraUses(_))));
    assert_eq!(state.camera_uses(), uses.as_slice());
}
