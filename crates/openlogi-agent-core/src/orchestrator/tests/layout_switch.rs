//! Keyboard layout switching: which layout each connect and disconnect asks
//! for, and when nothing is asked. A recording switcher stands in for Windows,
//! so no test touches the real input layout.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_core::config::{Config, DisconnectLayout, InputLayoutId, LayoutSwitch};
use openlogi_core::device::DeviceInventory;
use openlogi_hook::InputLayout;

use super::direct_inventory;
use crate::layout_switch::{
    CONNECT_DELAY, DISCONNECT_GRACE, LayoutNotice, LayoutRequest, LayoutSwitcher,
};
use crate::observable::ObservableState;
use crate::orchestrator::Orchestrator;

/// The config key the keyboard with serial `ABC123` resolves to.
const KEY: &str = "serial:abc123";
/// The config key of the second keyboard, serial `DEF456`.
const OTHER_KEY: &str = "serial:def456";

const US: u32 = 0x0409_0409;
const DE: u32 = 0x0407_0407;
const PT: u32 = 0x0416_0416;
/// Not installed in the recording switcher.
const MISSING: u32 = 0x0000_0001;

fn id(raw: u32) -> InputLayoutId {
    InputLayoutId::from_raw(raw)
}

/// Stands in for Windows: a fixed installed list, settable current and default
/// layouts, and every request recorded.
struct Recording {
    layouts: Vec<InputLayout>,
    default: Mutex<Option<InputLayoutId>>,
    current: Mutex<Option<InputLayoutId>>,
    requests: Mutex<Vec<LayoutRequest>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Recording {
    fn set_current(&self, layout: Option<InputLayoutId>) {
        *lock(&self.current) = layout;
    }

    fn take(&self) -> Vec<LayoutRequest> {
        std::mem::take(&mut *lock(&self.requests))
    }
}

impl LayoutSwitcher for Recording {
    fn installed(&self) -> Vec<InputLayout> {
        self.layouts.clone()
    }

    fn system_default(&self) -> Option<InputLayoutId> {
        *lock(&self.default)
    }

    fn current(&self) -> Option<InputLayoutId> {
        *lock(&self.current)
    }

    fn request(&self, request: LayoutRequest) {
        lock(&self.requests).push(request);
    }
}

fn recording(current: Option<u32>) -> Arc<Recording> {
    let layout = |raw, label: &str| InputLayout {
        id: id(raw),
        label: label.to_owned(),
    };
    Arc::new(Recording {
        layouts: vec![
            layout(US, "English (United States)"),
            layout(DE, "German (Germany)"),
            layout(PT, "Portuguese (Brazil)"),
        ],
        default: Mutex::new(Some(id(PT))),
        current: Mutex::new(current.map(id)),
        requests: Mutex::new(Vec::new()),
    })
}

fn wired(config: Config, switcher: &Arc<Recording>) -> (Orchestrator, Arc<ObservableState>) {
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let mut orch = Orchestrator::new(config, Arc::clone(&observable));
    let shared: Arc<dyn LayoutSwitcher> = switcher.clone();
    orch.set_layout_switcher(shared);
    (orch, observable)
}

fn enabled(on_connect: u32, on_disconnect: DisconnectLayout) -> LayoutSwitch {
    LayoutSwitch {
        enabled: true,
        on_connect: Some(id(on_connect)),
        on_disconnect,
    }
}

fn configured(setting: LayoutSwitch) -> Config {
    let mut config = Config::default();
    config.set_layout_switch(KEY, setting);
    config
}

/// Refresh the inventory with each `(serial, online)` keyboard, in order.
fn refresh(orch: &mut Orchestrator, keyboards: &[(&str, bool)]) {
    let inventories: Vec<DeviceInventory> = keyboards
        .iter()
        .map(|(serial, online)| {
            let unit = if *serial == "ABC123" {
                [1, 2, 3, 4]
            } else {
                [5, 6, 7, 8]
            };
            let mut inventory = direct_inventory(Some(*serial), unit);
            inventory.paired[0].online = *online;
            inventory
        })
        .collect();
    orch.refresh_inventory(&inventories, &[], false);
}

fn request(target: u32, label: &str, delay: Duration) -> LayoutRequest {
    LayoutRequest {
        target: id(target),
        label: label.to_owned(),
        delay,
        notice: LayoutNotice::Show { language: None },
    }
}

const US_LABEL: &str = "English (United States)";
const DE_LABEL: &str = "German (Germany)";
const PT_LABEL: &str = "Portuguese (Brazil)";

#[tokio::test]
async fn the_first_inventory_with_the_keyboard_online_counts_as_a_connect() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::SystemDefault)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    assert_eq!(switcher.take(), vec![request(US, US_LABEL, CONNECT_DELAY)]);
}

#[tokio::test]
async fn a_keyboard_that_stays_online_switches_nothing_more() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::SystemDefault)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();
    refresh(&mut orch, &[("ABC123", true)]);
    assert!(switcher.take().is_empty());
}

#[tokio::test]
async fn leaving_by_going_offline_or_by_leaving_requests_the_default_after_the_grace() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::SystemDefault)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();

    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(PT, PT_LABEL, DISCONNECT_GRACE)]
    );

    refresh(&mut orch, &[("ABC123", true)]);
    assert_eq!(switcher.take(), vec![request(US, US_LABEL, CONNECT_DELAY)]);

    refresh(&mut orch, &[]);
    assert_eq!(
        switcher.take(),
        vec![request(PT, PT_LABEL, DISCONNECT_GRACE)]
    );
}

#[tokio::test]
async fn previous_returns_the_layout_active_at_connect() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::Previous)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();
    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(DE, DE_LABEL, DISCONNECT_GRACE)]
    );
}

#[tokio::test]
async fn previous_on_a_first_connect_with_the_target_active_returns_the_target() {
    // The target is already active at the first connect, so nothing else was in
    // use before: "previous" is the target itself.
    let switcher = recording(Some(US));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::Previous)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();
    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(US, US_LABEL, DISCONNECT_GRACE)]
    );
}

#[tokio::test]
async fn a_reconnect_that_finds_the_target_active_keeps_the_remembered_layout() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::Previous)),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();
    // The connect switch has landed: the target is active.
    switcher.set_current(Some(id(US)));
    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(DE, DE_LABEL, DISCONNECT_GRACE)]
    );
    // Back within the grace: the target is still the one in use.
    refresh(&mut orch, &[("ABC123", true)]);
    assert_eq!(switcher.take(), vec![request(US, US_LABEL, CONNECT_DELAY)]);
    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(DE, DE_LABEL, DISCONNECT_GRACE)]
    );
}

#[tokio::test]
async fn a_named_layout_is_requested_on_leaving() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(US, DisconnectLayout::Layout(id(PT)))),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    switcher.take();
    refresh(&mut orch, &[("ABC123", false)]);
    assert_eq!(
        switcher.take(),
        vec![request(PT, PT_LABEL, DISCONNECT_GRACE)]
    );
}

#[tokio::test]
async fn a_disabled_setting_requests_nothing_in_either_direction() {
    let switcher = recording(Some(DE));
    let setting = LayoutSwitch {
        enabled: false,
        ..enabled(US, DisconnectLayout::Layout(id(PT)))
    };
    let (mut orch, _) = wired(configured(setting), &switcher);
    refresh(&mut orch, &[("ABC123", true)]);
    refresh(&mut orch, &[("ABC123", false)]);
    assert!(switcher.take().is_empty());
}

#[tokio::test]
async fn no_on_connect_layout_requests_nothing_in_either_direction() {
    let switcher = recording(Some(DE));
    let setting = LayoutSwitch {
        enabled: true,
        on_connect: None,
        on_disconnect: DisconnectLayout::Layout(id(PT)),
    };
    let (mut orch, _) = wired(configured(setting), &switcher);
    refresh(&mut orch, &[("ABC123", true)]);
    refresh(&mut orch, &[("ABC123", false)]);
    assert!(switcher.take().is_empty());
}

#[tokio::test]
async fn a_layout_that_is_not_installed_requests_nothing() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(
        configured(enabled(MISSING, DisconnectLayout::Layout(id(MISSING)))),
        &switcher,
    );
    refresh(&mut orch, &[("ABC123", true)]);
    refresh(&mut orch, &[("ABC123", false)]);
    assert!(switcher.take().is_empty());
}

#[tokio::test]
async fn enabling_the_setting_while_online_switches_nothing_on_an_unchanged_inventory() {
    let switcher = recording(Some(DE));
    let (mut orch, _) = wired(Config::default(), &switcher);
    refresh(&mut orch, &[("ABC123", true)]);
    assert!(switcher.take().is_empty());

    let _ = orch.replace_config(configured(enabled(US, DisconnectLayout::SystemDefault)));
    refresh(&mut orch, &[("ABC123", true)]);
    assert!(switcher.take().is_empty());
}

#[tokio::test]
async fn the_notice_follows_the_setting_and_the_configured_language() {
    let switcher = recording(Some(DE));
    let mut config = configured(enabled(US, DisconnectLayout::SystemDefault));
    config.app_settings.layout_notices = false;
    let (mut orch, _) = wired(config, &switcher);
    refresh(&mut orch, &[("ABC123", true)]);
    assert_eq!(
        switcher.take()[0].notice,
        LayoutNotice::Silent,
        "notices off means silent"
    );

    let switcher = recording(Some(DE));
    let mut config = configured(enabled(US, DisconnectLayout::SystemDefault));
    config.app_settings.language = Some("fr".to_owned());
    let (mut orch, _) = wired(config, &switcher);
    refresh(&mut orch, &[("ABC123", true)]);
    assert_eq!(
        switcher.take()[0].notice,
        LayoutNotice::Show {
            language: Some("fr".to_owned())
        }
    );
}

#[tokio::test]
async fn two_keyboards_act_independently() {
    let switcher = recording(Some(DE));
    let mut config = configured(enabled(US, DisconnectLayout::Previous));
    config.set_layout_switch(OTHER_KEY, enabled(US, DisconnectLayout::SystemDefault));
    let (mut orch, _) = wired(config, &switcher);

    refresh(&mut orch, &[("ABC123", true), ("DEF456", true)]);
    assert_eq!(
        switcher.take(),
        vec![
            request(US, US_LABEL, CONNECT_DELAY),
            request(US, US_LABEL, CONNECT_DELAY),
        ]
    );

    refresh(&mut orch, &[("DEF456", true)]);
    assert_eq!(
        switcher.take(),
        vec![request(DE, DE_LABEL, DISCONNECT_GRACE)],
        "only the first keyboard left"
    );

    refresh(&mut orch, &[]);
    assert_eq!(
        switcher.take(),
        vec![request(PT, PT_LABEL, DISCONNECT_GRACE)],
        "the second keyboard's own rule applies when it leaves"
    );
}

#[tokio::test]
async fn an_orchestrator_without_a_switcher_posts_no_notice() {
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let mut orch = Orchestrator::new(
        configured(enabled(US, DisconnectLayout::SystemDefault)),
        Arc::clone(&observable),
    );
    refresh(&mut orch, &[("ABC123", true)]);
    refresh(&mut orch, &[("ABC123", false)]);
    assert!(observable.notices().observe(0).await.notices.is_empty());
}
