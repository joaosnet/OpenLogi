//! "Reapply on reconnect": the per-device switch is stored in `config.toml`,
//! defaults on, and a save that fails leaves the stored value in place.

use super::device_list;
use super::fn_lock::drain;
use super::*;
use crate::ipc::Command;
use openlogi_core::config::ConfigFile;
use openlogi_fixture::{CANONICAL_DEVICE_PROFILE_JSON, DeviceProfile};

/// The known mouse on its cable, as the other state tests see it.
fn mouse_state(
    config: Config,
    persistence: ConfigPersistence,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0])],
        persistence,
        ..Sources::in_memory(config, &resolver, commands)
    });
    drain(&mut receiver);
    (state, receiver)
}

fn mouse_key(state: &AppState) -> DeviceKey {
    state
        .current_record()
        .expect("the mouse is selected")
        .device_key()
}

#[test]
fn switching_off_persists_the_opt_out_and_on_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let (mut state, mut receiver) = mouse_state(config, ConfigPersistence::UserFile(file));
    let key = mouse_key(&state);
    assert_eq!(state.current_reapply_on_reconnect(), Some(true));

    let events = state.commit_reapply_on_reconnect(&key, false);

    assert_eq!(events, [StateEvent::DeviceConfigChanged(key.clone())]);
    assert_eq!(state.current_reapply_on_reconnect(), Some(false));
    assert!(!state.config.reapply_on_reconnect(KNOWN_MOUSE_KEY));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("reapply_on_reconnect = false"),
        "the opt-out is written to the file: {text}"
    );
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [Command::ReloadConfig(_)]
    ));

    let _ = state.commit_reapply_on_reconnect(&key, true);

    assert_eq!(state.current_reapply_on_reconnect(), Some(true));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("reapply_on_reconnect"),
        "switching back on leaves no line in the file: {text}"
    );
}

#[test]
fn committing_the_stored_value_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let (mut state, mut receiver) = mouse_state(config, ConfigPersistence::UserFile(file));
    let key = mouse_key(&state);
    let before = std::fs::read_to_string(&path).ok();

    let _ = state.commit_reapply_on_reconnect(&key, true);

    assert_eq!(state.current_reapply_on_reconnect(), Some(true));
    assert_eq!(std::fs::read_to_string(&path).ok(), before);
    assert!(drain(&mut receiver).is_empty(), "no reload for a no-op");
}

#[test]
fn a_failed_save_keeps_the_stored_value() {
    let (mut state, _receiver) = mouse_state(
        Config::ephemeral(),
        ConfigPersistence::ReadOnly("read-only".into()),
    );
    let key = mouse_key(&state);

    let _ = state.commit_reapply_on_reconnect(&key, false);

    assert_eq!(
        state.current_reapply_on_reconnect(),
        Some(true),
        "the file still says on, so the switch must not show off"
    );
    assert!(state.config.reapply_on_reconnect(KNOWN_MOUSE_KEY));
}

/// The canonical fixture has a standalone raw-HID light, which has no route
/// the agent writes through, next to the paired and direct HID++ devices.
#[test]
fn the_switch_is_only_for_a_persistent_hidpp_device() {
    let profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile parses");
    profile.validate().expect("canonical profile validates");
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
    let snapshot = device_list::snapshot_candidate(&profile);
    let _ = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
    let select = |state: &mut AppState, unit: [u8; 4]| {
        let index = state
            .devices()
            .iter()
            .position(|record| record.unit_id == unit)
            .expect("the canonical device is projected");
        let _ = state.select_device(index);
    };

    select(&mut state, [79, 76, 68, 4]);
    assert_eq!(
        state.current_reapply_on_reconnect(),
        None,
        "a standalone light has no HID++ route to write through"
    );

    select(&mut state, [79, 76, 68, 3]);
    assert_eq!(state.current_reapply_on_reconnect(), Some(true));
}
