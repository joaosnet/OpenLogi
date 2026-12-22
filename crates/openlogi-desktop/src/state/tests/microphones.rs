//! The microphone list and the Privacy choices: stored in the settings, written
//! to the config, and shown as rows. The tests inject their own microphone list
//! and never read the real devices. Windows only, like the choices themselves.

use openlogi_core::config::{ChosenMicrophone, Config, MicrophoneTargets};
use openlogi_hook::{Microphone, MicrophoneConnection, MuteState};

use crate::services::assets::AssetResolver;
use crate::state::{
    AppState, ChoiceStatus, MicrophoneRow, MicrophoneStatus, Sources, StateEvent, microphone_rows,
};

fn microphone(id: &str, name: &str) -> Microphone {
    Microphone {
        id: id.to_owned(),
        name: name.to_owned(),
        connection: MicrophoneConnection::Connected {
            mute: MuteState::Live,
        },
        system_default: false,
    }
}

fn chosen(id: &str, name: &str) -> ChosenMicrophone {
    ChosenMicrophone {
        id: id.to_owned(),
        name: name.to_owned(),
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

#[test]
fn a_new_microphone_list_is_stored_and_reported_only_when_it_changes() {
    let mut state = state();
    let list = vec![microphone("a", "Desk"), microphone("b", "Headset")];

    assert_eq!(
        state.set_microphones(list.clone()),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.microphones(), list.as_slice());
    assert_eq!(state.set_microphones(list), []);
}

#[test]
fn the_mute_targets_are_stored() {
    let mut state = state();

    assert_eq!(
        state.commit_microphone_targets(MicrophoneTargets::SystemDefault),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.microphones,
        MicrophoneTargets::SystemDefault
    );
    assert_eq!(
        state.commit_microphone_targets(MicrophoneTargets::SystemDefault),
        [StateEvent::SettingsChanged]
    );
}

#[test]
fn choosing_a_microphone_adds_it_once_and_unchoosing_removes_it() {
    let mut state = state();

    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "Desk"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "Desk"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.app_settings().privacy.chosen_microphones,
        vec![chosen("a", "Desk")]
    );

    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "Desk"), ChoiceStatus::NotChosen),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().privacy.chosen_microphones.is_empty());
    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "Desk"), ChoiceStatus::NotChosen),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().privacy.chosen_microphones.is_empty());
}

#[test]
fn choosing_an_id_again_refreshes_its_stored_name() {
    let mut state = state();

    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "Old name"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(
        state.commit_microphone_chosen(&chosen("a", "New name"), ChoiceStatus::Chosen),
        [StateEvent::SettingsChanged]
    );

    assert_eq!(
        state.app_settings().privacy.chosen_microphones,
        vec![chosen("a", "New name")]
    );
}

#[test]
fn rows_list_the_microphones_then_chosen_ones_that_are_not_attached() {
    let catalog = [microphone("a", "Desk"), microphone("b", "Headset")];
    let chosen_list = [chosen("c", "Old webcam"), chosen("b", "Headset")];

    assert_eq!(
        microphone_rows(&catalog, &chosen_list),
        vec![
            MicrophoneRow {
                id: "a".to_owned(),
                name: "Desk".to_owned(),
                status: MicrophoneStatus::Connected,
                chosen: false,
            },
            MicrophoneRow {
                id: "b".to_owned(),
                name: "Headset".to_owned(),
                status: MicrophoneStatus::Connected,
                chosen: true,
            },
            MicrophoneRow {
                id: "c".to_owned(),
                name: "Old webcam".to_owned(),
                status: MicrophoneStatus::Disconnected,
                chosen: true,
            },
        ]
    );
}
