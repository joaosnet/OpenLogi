//! App-level settings (launch-at-login, theme, assets, language).

use super::device_key::DeviceKey;
use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::platform::app_icon::AppIconExt as _;
use gpui_kit::component::ThemeMode;
use openlogi_core::config::{
    AppIcon, AppSettings, Appearance, AssetSourcePreference, DeviceViewMode, MomentumScrolling,
    MouseProfileTarget, ThumbwheelSensitivity, UiScale, VerticalScrollSensitivity,
};
#[cfg(target_os = "windows")]
use openlogi_core::config::{
    CameraPlaceholder, CameraTargets, ChosenCamera, ChosenMicrophone, ImageFit, MicrophoneTargets,
    PlaceholderFallback,
};
use openlogi_core::hid::DeviceRoute;
use openlogi_core::update_feed::UpdateChannel;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

/// Whether a device is on its Privacy page chosen list. Names the two states
/// that a `bool` would otherwise carry.
#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceStatus {
    /// The device is on the chosen list.
    Chosen,
    /// The device is not on the chosen list.
    NotChosen,
}

/// Put `entry` on a chosen list or take it off. A chosen entry already in the
/// list is replaced so its stored name follows the latest read. Returns whether
/// the list changed.
#[cfg(target_os = "windows")]
fn set_choice<T: Clone + PartialEq>(
    list: &mut Vec<T>,
    entry: &T,
    same_device: impl Fn(&T) -> bool,
    status: ChoiceStatus,
) -> bool {
    match (list.iter().position(same_device), status) {
        (Some(index), ChoiceStatus::Chosen) => {
            if list[index] == *entry {
                return false;
            }
            list[index] = entry.clone();
            true
        }
        (None, ChoiceStatus::Chosen) => {
            list.push(entry.clone());
            true
        }
        (Some(index), ChoiceStatus::NotChosen) => {
            list.remove(index);
            true
        }
        (None, ChoiceStatus::NotChosen) => false,
    }
}

impl AppState {
    /// App-wide settings backing the Settings window (launch-at-login,
    /// update check). Read-only view; mutate via the `commit_*` methods below
    /// so the change is persisted.
    #[must_use]
    pub fn app_settings(&self) -> &AppSettings {
        &self.config.app_settings
    }
    /// Toggle launch-at-login by persisting it to `config.toml` — which *is*
    /// the switch: the agent reads it (see `platform::registration`), and on
    /// Linux/Windows reconciles its autostart on config reload. Registration
    /// is only ensured opportunistically here, healing drift without
    /// re-prompting — and giving a dev build its explicit way in. Disk
    /// failures restore the persisted value and surface a config error.
    pub fn commit_launch_at_login(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.launch_at_login == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.launch_at_login = enabled);
        if self.persist_and_reload("launch-at-login setting")
            && let Err(error) = crate::platform::registration::ensure_registered()
        {
            tracing::warn!(error, enabled, "service registration failed");
        }
        StateEvent::SettingsChanged.into()
    }
    /// Toggle the menu-bar (status item) icon preference and persist it. The
    /// icon is hosted by the always-on agent: on macOS the `ReloadConfig` this
    /// triggers installs or removes the status item live; the Windows
    /// notification-area icon follows on the agent's next launch. An
    /// already-set value writes nothing and is still reported.
    ///
    /// The callers are the menu-bar / notification-area toggle in Settings,
    /// shown only where there's a tray (macOS + Windows), so the setter is
    /// gated the same way to stay dead-code-clean on Linux.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn commit_show_in_menu_bar(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.show_in_menu_bar == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.show_in_menu_bar = enabled);
        self.persist_and_reload("show-in-menu-bar setting");
        StateEvent::SettingsChanged.into()
    }
    /// Toggle the opt-in update check and persist it. No immediate side effect
    /// beyond the next launch reading the new value. An already-set value
    /// writes nothing and is still reported.
    pub fn commit_check_for_updates(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.check_for_updates == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.check_for_updates = enabled);
        self.persist_config("update-check setting");
        StateEvent::SettingsChanged.into()
    }
    /// Pick the update channel and persist it. The updater reads it at the
    /// next launch, so there is no immediate side effect here. An
    /// already-picked channel writes nothing and is still reported.
    pub fn commit_update_channel(&mut self, channel: UpdateChannel) -> StateEvents {
        if self.config.app_settings.update_channel == Some(channel) {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.update_channel = Some(channel));
        self.persist_config("update-channel setting");
        StateEvent::SettingsChanged.into()
    }
    /// Toggle opt-in automatic install and persist it. The launch-time updater
    /// observer reads this live, so a newer version found after this is enabled
    /// downloads and stages on its own; no immediate side effect here. An
    /// already-set value writes nothing and is still reported.
    pub fn commit_auto_install_updates(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.auto_install_updates == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.auto_install_updates = enabled);
        self.persist_config("auto-install setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the light/dark appearance preference. The caller re-applies the
    /// live theme via [`crate::ui::theme::apply_from_settings`]; this only
    /// writes the choice. An already-set value writes nothing and is still
    /// reported.
    pub fn commit_appearance(&mut self, appearance: Appearance) -> StateEvents {
        if self.config.app_settings.appearance == appearance {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.appearance = appearance);
        self.persist_config("appearance setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the text and interface scale. Open window roots apply the new
    /// rem size when the caller refreshes them. An already-set value writes
    /// nothing and is still reported.
    pub fn commit_ui_scale(&mut self, scale: UiScale) -> StateEvents {
        if self.config.app_settings.ui_scale == scale {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.ui_scale = scale);
        self.persist_config("UI scale setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the chosen theme name for one mode's slot (`None` = the OpenLogi
    /// brand theme). An already-set value writes nothing and is still reported.
    pub fn commit_theme(&mut self, mode: ThemeMode, name: Option<String>) -> StateEvents {
        let current = match mode {
            ThemeMode::Light => &self.config.app_settings.theme_light,
            ThemeMode::Dark => &self.config.app_settings.theme_dark,
        };
        if *current == name {
            return StateEvent::SettingsChanged.into();
        }
        self.config.edit(|config| {
            let slot = match mode {
                ThemeMode::Light => &mut config.app_settings.theme_light,
                ThemeMode::Dark => &mut config.app_settings.theme_dark,
            };
            *slot = name;
        });
        self.persist_config("theme setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the chosen app icon and wear it now. Unlike the theme settings
    /// this one leaves the process twice over: the icon is written onto the app
    /// bundle so it survives a quit, and the agent is told so it can restyle
    /// the menu-bar item — the one surface showing an icon that the GUI cannot
    /// reach. An already-set value writes nothing and is still reported.
    pub fn commit_app_icon(&mut self, icon: AppIcon) -> StateEvents {
        if self.config.app_settings.app_icon == icon {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.app_icon = icon);
        // Only wear what the config kept: a failed write rolls the setting
        // back, and an icon applied over that would outlive the choice it came
        // from — Finder would show one thing and Settings another.
        if self.persist_and_reload("app icon setting") {
            icon.apply();
        }
        StateEvent::SettingsChanged.into()
    }
    /// Persist the UI corner-radius override (`None` = each theme's own
    /// radius). An already-set value writes nothing and is still reported.
    pub fn commit_ui_radius(&mut self, radius: Option<u8>) -> StateEvents {
        if self.config.app_settings.ui_radius == radius {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.ui_radius = radius);
        self.persist_config("UI radius setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the Home device-gallery layout. An already-set value writes
    /// nothing and is still reported.
    pub fn commit_device_view_mode(&mut self, mode: DeviceViewMode) -> StateEvents {
        if self.config.app_settings.device_view_mode == mode {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.device_view_mode = mode);
        self.persist_config("device view mode");
        StateEvent::SettingsChanged.into()
    }
    /// Whether OpenLogi manages `key` (capture + volatile re-apply).
    #[must_use]
    pub fn device_enabled(&self, key: &str) -> bool {
        self.config.device_enabled(key)
    }

    /// The "Reapply on reconnect" switch of the active device: `None` when the
    /// device has none, else whether the agent pushes its saved settings when
    /// it connects again. Only a persistent HID++ device has the switch; a
    /// camera, a standalone raw-HID light and an offline placeholder do not.
    #[must_use]
    pub fn current_reapply_on_reconnect(&self) -> Option<bool> {
        let record = self.current_record()?;
        let key = record.persistent_config_key()?;
        let route = record.route.as_ref()?;
        (!matches!(route, DeviceRoute::RawHid { .. }))
            .then(|| self.config.reapply_on_reconnect(key))
    }

    /// Whether the agent writes `key`'s saved settings again when the device
    /// connects, as its "Reapply on reconnect" switch says. The one owner of
    /// that question: the pointer-speed refusal clears on reconnect through it,
    /// and so does the note that tells the user about it.
    #[must_use]
    pub(crate) fn reconnect_rewrites_settings(&self, key: &DeviceKey) -> bool {
        self.config.reapply_on_reconnect(key.as_str())
    }

    /// Set the user-facing name of one gallery device. Whitespace-only names
    /// clear the alias and restore the hardware model name. `record_key` is
    /// distinct per live serial-less camera even though their hardware settings
    /// intentionally share a model-scoped config key.
    pub fn commit_device_custom_name(
        &mut self,
        record_key: &str,
        custom_name: &str,
    ) -> StateEvents {
        let custom_name = match custom_name.trim() {
            "" => None,
            name => Some(name.to_string()),
        };
        if self.config.device_custom_name(record_key) == custom_name.as_deref() {
            return StateEvent::InventoryChanged.into();
        }
        self.config.edit(|config| {
            config.set_device_custom_name(record_key, custom_name.clone());
        });
        if !self.persist_config("device name") {
            return StateEvent::InventoryChanged.into();
        }
        self.refresh_display_names(|key| key == record_key);
        StateEvent::InventoryChanged.into()
    }

    /// Enable or disable OpenLogi's management of `key` and persist it. The
    /// agent tears down or re-arms the device's capture session on reload.
    pub fn commit_device_enabled(&mut self, key: &DeviceKey, enabled: bool) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.clone()).into();
        let key = key.as_str();
        if self.config.device_enabled(key) == enabled {
            return events;
        }
        self.config
            .edit(|config| config.set_device_enabled(key, enabled));
        self.persist_and_reload("device enabled");
        events
    }

    /// Set whether the agent pushes `key`'s saved settings when the device
    /// connects again, and persist it. A failed save restores the stored value,
    /// so the switch never shows a value the file does not hold.
    pub fn commit_reapply_on_reconnect(&mut self, key: &DeviceKey, reapply: bool) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.clone()).into();
        let key = key.as_str();
        if self.config.reapply_on_reconnect(key) == reapply {
            return events;
        }
        self.config
            .edit(|config| config.set_reapply_on_reconnect(key, reapply));
        self.persist_and_reload("reapply on reconnect");
        events
    }

    /// The effective thumb-wheel sensitivity for `key` (its per-device
    /// override, else the app-wide default).
    #[must_use]
    pub fn device_thumbwheel_sensitivity(&self, key: &str) -> ThumbwheelSensitivity {
        self.config.thumbwheel_sensitivity(key)
    }

    /// Set `key`'s per-device thumb-wheel sensitivity override and persist it.
    /// Committing the app-wide default *clears* the override — the slider is
    /// the device's only sensitivity control, so landing on the default is the
    /// "no override" gesture, and the device goes back to following Settings →
    /// General instead of pinning today's default forever. The agent picks the
    /// change up through the reloaded capture plans. A stored override that
    /// would not change writes nothing and is still reported.
    pub fn commit_device_thumbwheel_sensitivity(
        &mut self,
        key: &DeviceKey,
        sensitivity: ThumbwheelSensitivity,
    ) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.clone()).into();
        let key = key.as_str();
        let override_value =
            (sensitivity != self.config.app_settings.thumbwheel_sensitivity).then_some(sensitivity);
        let stored = self
            .config
            .devices
            .get(key)
            .and_then(|d| d.thumbwheel_sensitivity);
        if stored == override_value {
            return events;
        }
        self.config.edit(|config| {
            config.set_device_thumbwheel_sensitivity(key, override_value);
        });
        self.persist_and_reload("device thumbwheel sensitivity");
        events
    }

    /// Set the app-wide default thumb-wheel sensitivity and persist it —
    /// devices without a per-device override follow it through the reloaded
    /// capture plans. An already-set value writes nothing and is still
    /// reported. Disk failures restore the persisted value and surface a
    /// configuration error.
    pub fn commit_thumbwheel_sensitivity(
        &mut self,
        sensitivity: ThumbwheelSensitivity,
    ) -> StateEvents {
        if self.config.app_settings.thumbwheel_sensitivity == sensitivity {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.thumbwheel_sensitivity = sensitivity);
        self.persist_and_reload("thumbwheel sensitivity");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the application target for mouse button profiles and reload the
    /// agent. An unchanged value writes nothing; failed saves restore the
    /// previous selection through the shared configuration rollback boundary.
    pub fn commit_mouse_profile_target(&mut self, target: MouseProfileTarget) -> StateEvents {
        if self.config.app_settings.mouse_profile_target == target {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.mouse_profile_target = target);
        self.persist_and_reload("mouse profile target");
        StateEvent::SettingsChanged.into()
    }
    /// Toggle finite animation for traditional mouse-wheel input and persist
    /// it. The agent publishes the change to the scroll worker on config
    /// reload. An already-set value writes nothing and is still reported; disk
    /// failures restore the persisted value.
    pub fn commit_smooth_scroll(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.smooth_scroll == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.smooth_scroll = enabled);
        self.persist_and_reload("smooth scroll");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the app-wide momentum-scrolling settings, the default for
    /// every device without its own. The agent reads them on config reload,
    /// and re-arms a smoothed wheel's capture when the switch flips. An
    /// unchanged value writes nothing and is still reported; disk failures
    /// restore the persisted value.
    pub fn commit_momentum_scrolling(&mut self, momentum: MomentumScrolling) -> StateEvents {
        if self.config.app_settings.momentum_scrolling == momentum {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.momentum_scrolling = momentum);
        self.persist_and_reload("momentum scrolling");
        StateEvent::SettingsChanged.into()
    }

    /// The effective momentum-scrolling settings for `key` (its per-device
    /// override, else the app-wide default).
    #[must_use]
    pub fn device_momentum_scrolling(&self, key: &str) -> MomentumScrolling {
        self.config.momentum_scrolling(key)
    }

    /// Whether `key` has its own momentum-scrolling settings.
    #[must_use]
    pub fn has_device_momentum_scrolling(&self, key: &str) -> bool {
        self.config
            .devices
            .get(key)
            .is_some_and(|device| device.momentum_scrolling.is_some())
    }

    /// Number of saved devices with their own momentum-scrolling settings,
    /// offline devices included.
    #[must_use]
    pub fn momentum_override_count(&self) -> usize {
        self.config
            .devices
            .values()
            .filter(|device| device.momentum_scrolling.is_some())
            .count()
    }

    /// Set `key`'s own momentum-scrolling settings and persist them.
    /// Settings equal to the app-wide ones *clear* the override, so the
    /// device follows Settings → General again instead of pinning today's
    /// values. The agent picks the change up through the reloaded capture
    /// plans. A stored override that would not change writes nothing and is
    /// still reported.
    pub fn commit_device_momentum_scrolling(
        &mut self,
        key: &DeviceKey,
        momentum: MomentumScrolling,
    ) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.clone()).into();
        let key = key.as_str();
        let override_value =
            (momentum != self.config.app_settings.momentum_scrolling).then_some(momentum);
        let stored = self
            .config
            .devices
            .get(key)
            .and_then(|device| device.momentum_scrolling);
        if stored == override_value {
            return events;
        }
        self.config.edit(|config| {
            config.set_device_momentum_scrolling(key, override_value);
        });
        self.persist_and_reload("device momentum scrolling");
        events
    }

    /// Toggle the overlay's low-battery notices and persist it. The agent
    /// decides when a battery is low, so it reads the new value on config
    /// reload; while off it posts no notice. An already-set value writes
    /// nothing and is still reported; disk failures restore the persisted
    /// value.
    pub fn commit_low_battery_notifications(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.low_battery_notifications == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.low_battery_notifications = enabled);
        self.persist_and_reload("low-battery notifications setting");
        StateEvent::SettingsChanged.into()
    }
    /// Toggle the overlay's lock-key indicator and persist it. The agent
    /// decides what the indicator shows, so it reads the new value on config
    /// reload; while off it shows nothing. An already-set value writes nothing
    /// and is still reported; disk failures restore the persisted value.
    pub fn commit_lock_key_notifications(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.lock_key_notifications == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.lock_key_notifications = enabled);
        self.persist_and_reload("lock-key notifications setting");
        StateEvent::SettingsChanged.into()
    }

    /// Toggle the on-screen notice shown when the agent switches the Windows
    /// layout, and persist it. The agent reads the new value on config reload.
    /// An already-set value writes nothing and is still reported.
    pub fn commit_layout_notices(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.layout_notices == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.layout_notices = enabled);
        self.persist_and_reload("layout switch notices setting");
        StateEvent::SettingsChanged.into()
    }
    /// Choose which microphones the mute action silences, and persist it. An
    /// already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_microphone_targets(&mut self, targets: MicrophoneTargets) -> StateEvents {
        if self.config.app_settings.privacy.microphones == targets {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.microphones = targets);
        self.persist_and_reload("microphone mute targets");
        StateEvent::SettingsChanged.into()
    }

    /// Add or remove one microphone from the chosen list, and persist it. Adding
    /// an id already in the list only refreshes its stored name. Removing an id
    /// not in the list writes nothing.
    #[cfg(target_os = "windows")]
    pub fn commit_microphone_chosen(
        &mut self,
        microphone: &ChosenMicrophone,
        status: ChoiceStatus,
    ) -> StateEvents {
        let changed = self.config.edit(|config| {
            set_choice(
                &mut config.app_settings.privacy.chosen_microphones,
                microphone,
                |item| item.id == microphone.id,
                status,
            )
        });
        if changed {
            self.persist_and_reload("chosen microphones");
        }
        StateEvent::SettingsChanged.into()
    }

    /// Choose which cameras the camera action turns off, and persist it. An
    /// already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_camera_targets(&mut self, targets: CameraTargets) -> StateEvents {
        if self.config.app_settings.privacy.cameras == targets {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.cameras = targets);
        self.persist_and_reload("camera targets");
        StateEvent::SettingsChanged.into()
    }

    /// Add or remove one camera from the chosen list, and persist it. Adding an
    /// id already in the list only refreshes its stored name. Removing an id not
    /// in the list writes nothing.
    #[cfg(target_os = "windows")]
    pub fn commit_camera_chosen(
        &mut self,
        camera: &ChosenCamera,
        status: ChoiceStatus,
    ) -> StateEvents {
        let changed = self.config.edit(|config| {
            set_choice(
                &mut config.app_settings.privacy.chosen_cameras,
                camera,
                |item| item.id == camera.id,
                status,
            )
        });
        if changed {
            self.persist_and_reload("chosen cameras");
        }
        StateEvent::SettingsChanged.into()
    }

    /// Turn the OpenLogi camera's virtual camera on or off, and persist it. An
    /// already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_virtual_camera_enabled(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.enabled == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.enabled = enabled);
        self.persist_and_reload("virtual camera setting");
        StateEvent::SettingsChanged.into()
    }

    /// Choose the physical camera the virtual camera shows, or `None` for the
    /// first connected camera, and persist it. An already-set value writes nothing
    /// and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_virtual_camera_source(&mut self, source: Option<ChosenCamera>) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.source == source {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.source = source);
        self.persist_and_reload("virtual camera source");
        StateEvent::SettingsChanged.into()
    }

    /// Choose what the virtual camera shows when the camera is off, and persist
    /// it. An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_camera_placeholder(&mut self, placeholder: CameraPlaceholder) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.placeholder == placeholder {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.placeholder = placeholder);
        self.persist_and_reload("virtual camera placeholder");
        StateEvent::SettingsChanged.into()
    }

    /// Choose what the virtual camera shows when there is no last camera image,
    /// and persist it. An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_placeholder_fallback(&mut self, fallback: PlaceholderFallback) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.fallback == fallback {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.fallback = fallback);
        self.persist_and_reload("virtual camera fallback");
        StateEvent::SettingsChanged.into()
    }

    /// Choose the image the virtual camera shows, or `None` for no image, and
    /// persist it. The file is checked right away so the page can warn when it is
    /// missing. An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_placeholder_image(&mut self, image: Option<PathBuf>) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.image == image {
            return StateEvent::SettingsChanged.into();
        }
        self.note_placeholder_image(image.as_deref());
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.image = image);
        self.persist_and_reload("virtual camera image");
        StateEvent::SettingsChanged.into()
    }

    /// Choose how the placeholder image fills the virtual camera's frame, and
    /// persist it. An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_image_fit(&mut self, fit: ImageFit) -> StateEvents {
        if self.config.app_settings.privacy.virtual_camera.fit == fit {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.virtual_camera.fit = fit);
        self.persist_and_reload("virtual camera image fit");
        StateEvent::SettingsChanged.into()
    }

    /// Toggle the on-screen notice shown when a microphone is muted or turned
    /// back on, and persist it. An already-set value writes nothing and is still
    /// reported.
    #[cfg(target_os = "windows")]
    pub fn commit_privacy_notices(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.privacy.notices == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.notices = enabled);
        self.persist_and_reload("microphone notices setting");
        StateEvent::SettingsChanged.into()
    }

    /// Keep the mute notice on screen while the microphones stay muted, and
    /// persist it. An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_privacy_keep_notice(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.privacy.keep_notice == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.keep_notice = enabled);
        self.persist_and_reload("keep microphone notice setting");
        StateEvent::SettingsChanged.into()
    }

    /// Keep the microphones muted after the computer restarts, and persist it.
    /// An already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_privacy_keep_after_restart(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.privacy.keep_after_restart == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.keep_after_restart = enabled);
        self.persist_and_reload("keep microphones muted after restart setting");
        StateEvent::SettingsChanged.into()
    }

    /// Show and record the programs that use a camera, and persist it. An
    /// already-set value writes nothing and is still reported.
    #[cfg(target_os = "windows")]
    pub fn commit_privacy_camera_use(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.privacy.camera_use == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.privacy.camera_use = enabled);
        self.persist_and_reload("camera use setting");
        StateEvent::SettingsChanged.into()
    }

    /// Toggle the administrator-mode notice in the main window and persist it.
    /// The window reads the new value on config reload; while off it shows no
    /// notice. An already-set value writes nothing and is still reported; disk
    /// failures restore the persisted value.
    pub fn commit_elevation_notice(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.elevation_notice == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.elevation_notice = enabled);
        self.persist_and_reload("administrator-mode notice setting");
        StateEvent::SettingsChanged.into()
    }
    /// Toggle the Previous/Next Desktop slide and persist it. The agent
    /// switches desktops, so it reads the new value on config reload; the
    /// next switch uses it. An already-set value writes nothing and is still
    /// reported; disk failures restore the persisted value.
    pub fn commit_animate_desktop_switch(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.animate_desktop_switch == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.animate_desktop_switch = enabled);
        self.persist_and_reload("desktop switch animation setting");
        StateEvent::SettingsChanged.into()
    }
    /// Set traditional vertical mouse-wheel sensitivity and persist it. The
    /// agent publishes the value to its scroll worker on config reload. An
    /// already-set value writes nothing and is still reported; disk failures
    /// restore the persisted value.
    pub fn commit_vertical_scroll_sensitivity(
        &mut self,
        sensitivity: VerticalScrollSensitivity,
    ) -> StateEvents {
        if self.config.app_settings.vertical_scroll_sensitivity == sensitivity {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.vertical_scroll_sensitivity = sensitivity);
        self.persist_and_reload("vertical scroll sensitivity");
        StateEvent::SettingsChanged.into()
    }
    pub fn commit_auto_download_assets(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.auto_download_assets == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.auto_download_assets = enabled);
        self.persist_config("auto-download-assets setting");
        StateEvent::SettingsChanged.into()
    }
    /// Persist the preferred device-asset source. The Settings view requests a
    /// refresh separately when automatic downloads are enabled, so this setter
    /// remains side-effect-free beyond configuration I/O.
    pub fn commit_asset_source(&mut self, source: AssetSourcePreference) -> StateEvents {
        if self.config.app_settings.asset_source == source {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.asset_source = source);
        self.persist_config("asset-source setting");
        StateEvent::SettingsChanged.into()
    }
    /// Record the answer to the first-run update-check prompt: enable (or leave
    /// disabled) the check, and mark the prompt as seen so it never reappears.
    /// Persists once.
    pub fn record_update_consent(&mut self, enabled: bool) -> StateEvents {
        self.config.edit(|config| {
            config.app_settings.check_for_updates = enabled;
            config.app_settings.update_prompt_seen = true;
        });
        self.persist_config("update-check consent");
        StateEvent::SettingsChanged.into()
    }
    /// The stored UI-language preference: `Some(code)` for an explicit choice,
    /// `None` for "follow system". Distinct from the *active* locale that
    /// `None` resolves to at startup, so the Settings picker can show "Follow
    /// system" as the selected option.
    #[must_use]
    pub fn language(&self) -> Option<&str> {
        self.config.app_settings.language.as_deref()
    }
    /// Set the UI language (`None` = follow system), persist it, and switch the
    /// process-global locale via [`openlogi_core::locale`]. Emitting the
    /// [`StateEvent::LanguageChanged`] this reports is what repaints open UI.
    /// An already-set value writes nothing and is still reported.
    pub fn commit_language(&mut self, language: Option<String>) -> StateEvents {
        if self.config.app_settings.language == language {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.language = language);
        // Reload, not just persist: the agent renders the menu-bar tray in the
        // configured language and relocalizes it on config reload.
        self.persist_and_reload("language setting");
        openlogi_core::locale::activate(self.config.app_settings.language.as_deref());
        StateEvents::from(StateEvent::LanguageChanged).and(StateEvent::SettingsChanged)
    }
}
