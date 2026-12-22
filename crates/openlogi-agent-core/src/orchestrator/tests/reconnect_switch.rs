//! "Reapply on reconnect" switched off: the arrivals that write nothing, and the
//! writes that still reach the device.

use super::disabled_keys::{Keyboard, keyboard_after_boot};
use super::saved_settings::{publish_fn_lock_keyboard, wait_for_writes};
use super::*;
use crate::orchestrator::devices::{reconnect_writing, wheel_write_skipped};
use crate::receiver_access::ExclusiveAccessReason;
use openlogi_core::hid::{DisableKeysMask, WriteError};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

const KEYBOARD_KEY: &str = "unit:a3000000";

/// A keyboard on a Bluetooth-direct node, scripted to count its Fn-lock
/// writes. Returns the orchestrator, the inventory entry to refresh with, the
/// keyboard's route and the write counter.
async fn fn_lock_keyboard(
    config: Config,
) -> (Orchestrator, DeviceInventory, DeviceRoute, Arc<AtomicUsize>) {
    let mut inventory = direct_inventory(None, [0xa3, 0, 0, 0]);
    inventory.paired[0].kind = openlogi_core::device::DeviceKind::Keyboard;
    let route = DeviceRoute::Direct {
        vendor_id: inventory.receiver.vendor_id,
        product_id: inventory.receiver.product_id,
    };
    let orch = orchestrator(config);
    let writes = publish_fn_lock_keyboard(&orch.shared.channel_registry, route.clone()).await;
    (orch, inventory, route, writes)
}

/// The keyboard is powered off overnight and comes back: with the switch off
/// nothing asks it for its saved Fn lock.
///
/// Each `refresh_inventory` call finishes its pass before it returns, and a
/// Fn-lock write is requested in that same call, so a ticket count of zero
/// after the return shows that the pass queued no write.
#[tokio::test]
async fn a_keyboard_returning_with_the_switch_off_gets_no_fn_lock_write() {
    let mut config = Config::default();
    config.set_fn_lock(KEYBOARD_KEY, true);
    config.set_reapply_on_reconnect(KEYBOARD_KEY, false);
    let (mut orch, inventory, route, writes) = fn_lock_keyboard(config).await;

    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    orch.refresh_inventory(&[], &[], false);
    assert!(orch.devices.is_empty());
    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);

    assert_eq!(orch.shared.fn_lock_order.requested(&route), 0);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

/// The same power-cycle return with the switch on writes the saved Fn lock
/// back, so the switch is the only thing that changes the outcome.
#[tokio::test]
async fn a_keyboard_returning_with_the_switch_on_gets_its_fn_lock_written() {
    let mut config = Config::default();
    config.set_fn_lock(KEYBOARD_KEY, true);
    let (mut orch, inventory, route, writes) = fn_lock_keyboard(config).await;

    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    wait_for_writes(&writes, 1).await;
    orch.refresh_inventory(&[], &[], false);
    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);

    wait_for_writes(&writes, 2).await;
    assert!(orch.shared.fn_lock_order.requested(&route) >= 2);
}

/// With the switch off a reload that changes the saved Fn lock still writes
/// it: the user changed the setting, so the device must receive it.
#[tokio::test]
async fn a_reload_changing_the_fn_lock_writes_with_the_switch_off() {
    let mut config = Config::default();
    config.set_fn_lock(KEYBOARD_KEY, false);
    config.set_reapply_on_reconnect(KEYBOARD_KEY, false);
    let (mut orch, inventory, route, writes) = fn_lock_keyboard(config).await;

    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert_eq!(orch.shared.fn_lock_order.requested(&route), 0);

    let mut changed = Config::default();
    changed.set_fn_lock(KEYBOARD_KEY, true);
    changed.set_reapply_on_reconnect(KEYBOARD_KEY, false);
    orch.reload_config(changed);

    assert_eq!(orch.shared.fn_lock_order.requested(&route), 1);
    wait_for_writes(&writes, 1).await;
}

fn switched_off(keys: &[&str]) -> Config {
    let mut config = Config::default();
    for key in keys {
        config.set_reapply_on_reconnect(key, false);
    }
    config
}

/// One device switched off does not stop the other device's write in the
/// same forced pass.
#[test]
fn a_switched_off_device_does_not_stop_another_in_the_same_pass() {
    let next = [dev("off", 1, true), dev("on", 2, true)];
    let prev = [dev("off", 1, false), dev("on", 2, false)];
    let (targets, _) = plan_reapply(&prev, &next, &BTreeMap::new(), Some(1), false);
    assert_eq!(targets, [0, 1]);
    let config = switched_off(&["off"]);
    assert_eq!(reconnect_writing(&config, &next, &targets), [1]);
}

/// A mouse with both HiResWheel settings.
fn wheel_mouse(key: &str) -> AgentDevice {
    let mut mouse = dev(key, 1, true);
    mouse.capabilities = Some(Capabilities {
        scroll_inversion: true,
        hires_wheel: true,
        ..Capabilities::default()
    });
    mouse
}

/// The wheel mode the agent wants for `mouse` under `config` with the hook in
/// `hook` and no selected device.
fn wanted(config: &Config, mouse: &AgentDevice, hook: bool) -> Option<WheelModeChange> {
    configured_wheel_mode(config, mouse, hook, None)
}

/// A switched-off mouse whose inversion is set.
fn inverted_switched_off() -> (Config, AgentDevice) {
    let mut config = switched_off(&["mouse"]);
    config.set_invert_scroll("mouse", true);
    (config, wheel_mouse("mouse"))
}

/// A reload that changes only another device leaves a switched-off wheel
/// alone.
#[test]
fn an_unrelated_reload_writes_no_wheel_for_a_switched_off_device() {
    let (previous, mouse) = inverted_switched_off();
    let mut unrelated = previous.clone();
    unrelated.set_device_enabled("other", false);
    let before = wanted(&previous, &mouse, false);
    let now = wanted(&unrelated, &mouse, false);
    assert!(wheel_write_skipped(&unrelated, &mouse, Some(&before), now));
}

/// A reload that changes the device's own inversion or resolution writes its
/// wheel, switched off or not.
#[test]
fn a_reload_writes_a_switched_off_wheel_whose_own_setting_changed() {
    let (previous, mouse) = inverted_switched_off();
    let before = wanted(&previous, &mouse, false);

    let mut inverted = previous.clone();
    inverted.set_invert_scroll("mouse", false);
    let now = wanted(&inverted, &mouse, false);
    assert_ne!(before, now);
    assert!(!wheel_write_skipped(&inverted, &mouse, Some(&before), now));

    let mut resolved = previous.clone();
    resolved.set_scroll_resolution("mouse", Some(ScrollResolution::High));
    let now = wanted(&resolved, &mouse, false);
    assert!(!wheel_write_skipped(&resolved, &mouse, Some(&before), now));
}

/// A hook state change that moves the wanted mode writes a switched-off
/// wheel. The smooth wheel diverts the wheel only while the hook runs, so the
/// wanted mode goes from a change to none. This runs through the
/// orchestrator, so the snapshot and the hook path are the real ones.
#[test]
fn a_hook_change_that_moves_the_wanted_mode_writes_a_switched_off_wheel() {
    let (mut config, mouse) = inverted_switched_off();
    config.set_invert_scroll("mouse", false);
    config.set_scroll_resolution("mouse", Some(ScrollResolution::Low));
    config.set_smooth_wheel("mouse", true);
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.current = 0;

    let before = orch.wanted_wheel_modes();
    assert_eq!(
        before.get("mouse"),
        Some(&Some(WheelModeChange::ResolutionAndInversion {
            resolution: ScrollResolution::Low,
            inverted: false,
        }))
    );
    orch.set_os_mouse_hook_available(true);
    let now = orch.wheel_mode_change(&orch.devices[0]);
    assert_eq!(now, None, "the hook diverts the wheel");
    assert!(!wheel_write_skipped(
        &orch.config,
        &orch.devices[0],
        before.get("mouse"),
        now
    ));
}

/// A hook state change that leaves the wanted mode as it was writes nothing
/// to a switched-off wheel.
#[test]
fn a_hook_change_that_keeps_the_wanted_mode_writes_no_switched_off_wheel() {
    let (config, mouse) = inverted_switched_off();
    let before = wanted(&config, &mouse, false);
    let now = wanted(&config, &mouse, true);
    assert_eq!(before, now);
    assert!(wheel_write_skipped(&config, &mouse, Some(&before), now));
}

/// A device missing from the snapshot is written, switched off or not.
#[test]
fn a_device_missing_from_the_snapshot_is_written() {
    let (config, mouse) = inverted_switched_off();
    let now = wanted(&config, &mouse, false);
    assert!(!wheel_write_skipped(&config, &mouse, None, now));
}

/// With the switch on every wheel write goes out, whatever the mode did.
#[test]
fn a_switched_on_wheel_is_written_whether_or_not_its_mode_changed() {
    let mut config = Config::default();
    config.set_invert_scroll("mouse", true);
    let mouse = wheel_mouse("mouse");
    let now = wanted(&config, &mouse, false);
    assert!(!wheel_write_skipped(&config, &mouse, Some(&now), now));
}

/// The keyboard `keyboard_after_boot` publishes: unit `01020304`.
const DISABLE_KEYS_KEYBOARD: &str = "unit:01020304";

/// A keyboard with Caps Lock saved as disabled and the switch off, started
/// past its boot ladder.
async fn switched_off_disable_keys_keyboard() -> (Orchestrator, Keyboard, DeviceInventory) {
    let mut config = Config::default();
    config.set_disabled_keys(
        DISABLE_KEYS_KEYBOARD,
        BTreeSet::from([DisableKey::CapsLock]),
    );
    config.set_reapply_on_reconnect(DISABLE_KEYS_KEYBOARD, false);
    keyboard_after_boot(config).await
}

/// Runs the confirming pass that follows a failed or cancelled manual change
/// and waits for the Disable Keys write it owes.
async fn expect_disable_keys_recovery(
    orchestrator: &mut Orchestrator,
    keyboard: &Keyboard,
    inventory: &DeviceInventory,
) {
    use std::time::Duration;

    orchestrator.refresh_inventory(std::slice::from_ref(inventory), &[], false);
    assert!(orchestrator.needs_reapply_confirmation());
    keyboard.clear_requested_features();
    orchestrator.refresh_inventory_for_settings_confirmation(
        std::slice::from_ref(inventory),
        &[],
        false,
    );
    tokio::time::timeout(Duration::from_secs(2), keyboard.write_notice.notified())
        .await
        .expect("recovery writes Disable Keys");
    keyboard.assert_only_disable_keys_feature();
}

/// A manual Disable Keys change that fails is still recovered with the switch
/// off: recovery restores the saved policy, it is not a reconnect write.
#[tokio::test]
async fn a_switched_off_keyboard_gets_disable_keys_recovery_after_a_failed_change() {
    use std::time::Duration;

    let (mut orchestrator, keyboard, inventory) = switched_off_disable_keys_keyboard().await;
    let shared = orchestrator.shared();
    let (refresh, requested) =
        crate::watchers::inventory::InventoryRefresh::test_settings_confirmation();
    shared.publish_inventory_refresh(refresh);

    let error = shared
        .set_disable_keys(&keyboard.route, DisableKeysMask::from_bits_retain(0x40))
        .await
        .expect_err("unsupported manual mask");
    assert!(matches!(error, WriteError::UnsupportedMask { .. }));
    tokio::time::timeout(Duration::from_secs(2), requested)
        .await
        .expect("failed request schedules production confirmation");

    expect_disable_keys_recovery(&mut orchestrator, &keyboard, &inventory).await;
}

/// The same recovery after a manual change is cancelled before it writes.
#[tokio::test]
async fn a_switched_off_keyboard_gets_disable_keys_recovery_after_a_cancelled_change() {
    use std::time::Duration;

    let (mut orchestrator, keyboard, inventory) = switched_off_disable_keys_keyboard().await;
    let shared = orchestrator.shared();
    let (refresh, abandoned) =
        crate::watchers::inventory::InventoryRefresh::test_settings_confirmation();
    shared.publish_inventory_refresh(refresh);
    let lease = shared
        .receiver_access
        .acquire_exclusive(ExclusiveAccessReason::Pairing)
        .await;
    {
        let mut manual =
            std::pin::pin!(shared.set_disable_keys(&keyboard.route, DisableKeysMask::EMPTY));
        assert!(futures_lite::future::poll_once(&mut manual).await.is_none());
    }
    drop(lease);
    tokio::time::timeout(Duration::from_secs(2), abandoned)
        .await
        .expect("cancelled worker released its pending intent");

    expect_disable_keys_recovery(&mut orchestrator, &keyboard, &inventory).await;
}

/// A keyboard that goes offline and comes back with the switch off still gets
/// a new capture generation: the capture rearm is not a settings write.
#[test]
fn a_switched_off_keyboard_returning_still_rearms_its_capture() {
    let mut config = Config::default();
    config.set_reapply_on_reconnect(KEYBOARD_KEY, false);
    let mut orch = orchestrator(config);
    let mut inventory = direct_inventory(None, [0xa3, 0, 0, 0]);
    inventory.paired[0].kind = openlogi_core::device::DeviceKind::Keyboard;
    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    let route = orch.devices[0].route.clone().expect("a direct route");
    let first = orch.capture_route_generations.get(&route).copied();
    assert!(first.is_some());

    orch.refresh_inventory(&[], &[], false);
    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);

    let returned = orch.capture_route_generations.get(&route).copied();
    assert!(
        returned > first,
        "the return gets a newer capture generation"
    );
}

/// Two keyboards that arrive in one pass: only the one switched off is kept
/// from its saved Fn lock, the other is still written.
#[tokio::test]
async fn two_keyboards_in_one_pass_write_only_the_one_switched_on() {
    const OFF: &str = "unit:a3000000";
    const ON: &str = "unit:a4000000";
    let mut config = Config::default();
    config.set_fn_lock(OFF, true);
    config.set_reapply_on_reconnect(OFF, false);
    config.set_fn_lock(ON, true);
    let mut orch = orchestrator(config);
    let inventory = two_bolt_keyboards();

    orch.refresh_inventory(std::slice::from_ref(&inventory), &[], false);

    let route = |key: &str| {
        orch.devices
            .iter()
            .find(|dev| dev.config_key == key)
            .and_then(|dev| dev.route.clone())
            .expect("a routed keyboard")
    };
    assert_eq!(orch.shared.fn_lock_order.requested(&route(OFF)), 0);
    assert_eq!(orch.shared.fn_lock_order.requested(&route(ON)), 1);
}

/// A Bolt receiver with two keyboards paired at slots 1 and 2.
fn two_bolt_keyboards() -> DeviceInventory {
    let paired = [(1, [0xa3, 0, 0, 0]), (2, [0xa4, 0, 0, 0])].map(|(slot, unit_id)| PairedDevice {
        slot,
        codename: Some("Keyboard".to_string()),
        wpid: None,
        kind: DeviceKind::Keyboard,
        online: true,
        battery: None,
        model_info: Some(DeviceModelInfo {
            entity_count: 1,
            serial_number: None,
            unit_id,
            transports: DeviceTransports::default(),
            model_ids: [0xb35b, 0, 0],
            extended_model_id: 2,
        }),
        capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
        settings_revision: 0,
        hidpp10: false,
    });
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("82839805".to_string()),
        },
        paired: paired.to_vec(),
    }
}

/// A failed manual change on a keyboard that stays online, with the switch
/// off, is still recovered when a system resume makes it a reapply target in
/// the same pass. The switched-off keyboard is in the volatile targets but
/// gets no saved-settings write, so its owed recovery must still be written.
#[tokio::test]
async fn a_switched_off_keyboard_recovers_when_a_resume_reapplies_it() {
    use std::time::Duration;

    let (mut orchestrator, keyboard, inventory) = switched_off_disable_keys_keyboard().await;
    let shared = orchestrator.shared();
    let (refresh, requested) =
        crate::watchers::inventory::InventoryRefresh::test_settings_confirmation();
    shared.publish_inventory_refresh(refresh);

    let error = shared
        .set_disable_keys(&keyboard.route, DisableKeysMask::from_bits_retain(0x40))
        .await
        .expect_err("unsupported manual mask");
    assert!(matches!(error, WriteError::UnsupportedMask { .. }));
    tokio::time::timeout(Duration::from_secs(2), requested)
        .await
        .expect("failed request schedules production confirmation");

    orchestrator.reapply_after_system_resume();
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert!(orchestrator.needs_reapply_confirmation());
    keyboard.clear_requested_features();
    orchestrator.reapply_after_system_resume();
    orchestrator.refresh_inventory_for_settings_confirmation(
        std::slice::from_ref(&inventory),
        &[],
        false,
    );

    tokio::time::timeout(Duration::from_secs(2), keyboard.write_notice.notified())
        .await
        .expect("the confirmation pass recovers Disable Keys");
    keyboard.assert_only_disable_keys_feature();
}
