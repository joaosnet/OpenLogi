//! Switch input layout on connect or disconnect: the three commits store what
//! they are given and reload the agent only when a value changes, and the
//! cache of installed layouts reports a change only when its list differs.
use super::fn_lock::{drain, keyboard_inventory};
use super::*;
use crate::services::ipc::Command;
use crate::state::layout_switch::InputLayoutCatalog;
use openlogi_core::config::{DisconnectLayout, InputLayoutId, LayoutSwitch};
use openlogi_hook::InputLayout;

const US: InputLayoutId = InputLayoutId::from_raw(0x0409_0409);
const PORTUGUESE_BRAZIL: InputLayoutId = InputLayoutId::from_raw(0x0416_0416);
const GERMAN: InputLayoutId = InputLayoutId::from_raw(0x0407_0407);

/// The fn-lock test keyboard, which has a persistent key to store settings under.
fn keyboard_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let inventory = keyboard_inventory(true);
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

/// The persistent config key of the selected keyboard.
fn config_key(state: &AppState) -> String {
    state
        .current_record()
        .expect("the keyboard is selected")
        .persistent_config_key()
        .expect("a unit id makes the keyboard persistent")
        .to_string()
}

fn layout(id: InputLayoutId, label: &str) -> InputLayout {
    InputLayout {
        id,
        label: label.to_string(),
    }
}

#[test]
fn committing_the_default_values_writes_nothing() {
    let (mut state, mut receiver) = keyboard_state();
    drain(&mut receiver);
    let key = state
        .current_record()
        .expect("the keyboard is selected")
        .device_key();
    assert_eq!(
        state.commit_layout_switch_enabled(false),
        [StateEvent::DeviceConfigChanged(key.clone())]
    );
    assert_eq!(
        state.commit_layout_on_connect(None),
        [StateEvent::DeviceConfigChanged(key.clone())]
    );
    assert_eq!(
        state.commit_layout_on_disconnect(DisconnectLayout::SystemDefault),
        [StateEvent::DeviceConfigChanged(key)]
    );
    assert!(drain(&mut receiver).is_empty());
    assert_eq!(state.current_layout_switch(), LayoutSwitch::default());
}

#[test]
fn the_enabled_switch_stores_the_value_and_reloads_once() {
    let (mut state, mut receiver) = keyboard_state();
    drain(&mut receiver);
    let key = config_key(&state);
    let device = state
        .current_record()
        .expect("the keyboard is selected")
        .device_key();
    assert_eq!(
        state.commit_layout_switch_enabled(true),
        [StateEvent::DeviceConfigChanged(device.clone())]
    );
    assert!(state.config.layout_switch(&key).enabled);
    assert!(state.current_layout_switch().enabled);
    let commands = drain(&mut receiver);
    assert!(
        matches!(commands.as_slice(), [Command::ReloadConfig(_)]),
        "only a reload reaches the agent, got {} commands",
        commands.len()
    );
    assert_eq!(
        state.commit_layout_switch_enabled(true),
        [StateEvent::DeviceConfigChanged(device)]
    );
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn the_connect_and_disconnect_choices_are_stored_and_reloaded() {
    let (mut state, mut receiver) = keyboard_state();
    drain(&mut receiver);
    let key = config_key(&state);
    let _ = state.commit_layout_on_connect(Some(PORTUGUESE_BRAZIL));
    let _ = state.commit_layout_on_disconnect(DisconnectLayout::Layout(US));
    let setting = state.config.layout_switch(&key);
    assert_eq!(setting.on_connect, Some(PORTUGUESE_BRAZIL));
    assert_eq!(setting.on_disconnect, DisconnectLayout::Layout(US));
    assert_eq!(drain(&mut receiver).len(), 2);
    let _ = state.commit_layout_on_connect(Some(PORTUGUESE_BRAZIL));
    let _ = state.commit_layout_on_disconnect(DisconnectLayout::Layout(US));
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn the_chosen_layouts_span_every_device_in_key_order_without_repeats() {
    let (mut state, _receiver) = keyboard_state();
    assert!(state.all_chosen_input_layouts().is_empty());
    // Two devices besides the selected keyboard, which has no setting yet.
    // Config keys sort, so "unit:00000001" comes first.
    state.config.edit(|config| {
        config.set_layout_switch(
            "unit:ffffffff",
            LayoutSwitch {
                enabled: true,
                on_connect: Some(US),
                on_disconnect: DisconnectLayout::Layout(GERMAN),
            },
        );
        config.set_layout_switch(
            "unit:00000001",
            LayoutSwitch {
                enabled: true,
                on_connect: Some(PORTUGUESE_BRAZIL),
                on_disconnect: DisconnectLayout::Layout(US),
            },
        );
    });
    assert_eq!(
        state.all_chosen_input_layouts(),
        [PORTUGUESE_BRAZIL, US, GERMAN]
    );
}

#[test]
fn the_cache_reports_a_change_only_when_the_list_differs() {
    let (mut state, _receiver) = keyboard_state();
    let catalog = InputLayoutCatalog::for_test(vec![layout(US, "English (US)")]);
    assert!(state.set_input_layouts(catalog.clone()));
    assert!(!state.set_input_layouts(catalog));
    let longer = InputLayoutCatalog::for_test(vec![
        layout(US, "English (US)"),
        layout(PORTUGUESE_BRAZIL, "Portuguese (Brazil)"),
    ]);
    assert!(state.set_input_layouts(longer));
    assert!(state.input_layouts().is_installed(PORTUGUESE_BRAZIL));
    assert_eq!(state.input_layouts().label(US), Some("English (US)"));
}
