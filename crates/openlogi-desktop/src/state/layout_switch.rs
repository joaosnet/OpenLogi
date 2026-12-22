//! Switching the Windows input layout when a keyboard connects or leaves: the
//! per-keyboard setting the agent acts on, and the cache of the layouts
//! installed in Windows that the keyboard card offers.
//!
//! The app only persists the setting and reloads the agent. The cache is read
//! from Windows when the main window opens and when it becomes active again, so
//! the card never calls Win32 while it renders.

use gpui::App;
use openlogi_core::config::{DisconnectLayout, InputLayoutId, LayoutSwitch};
use openlogi_hook::InputLayout;
use tracing::debug;

use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::state::devices::DeviceRecord;

/// The layouts installed in Windows, the name of the Windows default, and the
/// names of layouts a keyboard's setting refers to that are no longer
/// installed. All names are resolved when the catalog is read, so the GUI
/// never calls Win32 while it renders. Empty on systems that have no input
/// layouts to switch between.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputLayoutCatalog {
    installed: Vec<InputLayout>,
    /// Names for the chosen layouts that are not installed any more.
    removed: Vec<InputLayout>,
    /// The default layout's name, when it is known.
    default_label: Option<String>,
}

impl InputLayoutCatalog {
    /// Read the installed layouts and the default from Windows, and resolve
    /// the names of `chosen` layouts that are no longer installed.
    #[must_use]
    pub fn read_system(chosen: &[InputLayoutId]) -> Self {
        let installed = openlogi_hook::installed_input_layouts();
        let default_label = openlogi_hook::default_input_layout().map(|id| {
            installed.iter().find(|layout| layout.id == id).map_or_else(
                || openlogi_hook::input_layout_label(id),
                |l| l.label.clone(),
            )
        });
        let removed = chosen
            .iter()
            .filter(|id| !installed.iter().any(|layout| layout.id == **id))
            .map(|&id| InputLayout {
                id,
                label: openlogi_hook::input_layout_label(id),
            })
            .collect();
        Self {
            installed,
            removed,
            default_label,
        }
    }

    /// The installed layouts, in the order Windows reports them.
    #[must_use]
    pub fn installed(&self) -> &[InputLayout] {
        &self.installed
    }

    /// The name of the Windows default layout, when it is known.
    #[must_use]
    pub fn default_label(&self) -> Option<&str> {
        self.default_label.as_deref()
    }

    /// Whether `id` is one of the installed layouts.
    #[must_use]
    pub fn is_installed(&self, id: InputLayoutId) -> bool {
        self.installed.iter().any(|layout| layout.id == id)
    }

    /// The name of `id`, whether it is installed or was removed since the
    /// setting chose it.
    #[must_use]
    pub fn label(&self, id: InputLayoutId) -> Option<&str> {
        self.installed
            .iter()
            .chain(&self.removed)
            .find(|layout| layout.id == id)
            .map(|layout| layout.label.as_str())
    }

    /// A catalog with `installed` as the installed layouts and no default or
    /// removed names, so tests never read the real Windows layouts.
    #[cfg(test)]
    pub(crate) fn for_test(installed: Vec<InputLayout>) -> Self {
        Self {
            installed,
            removed: Vec::new(),
            default_label: None,
        }
    }
}

impl AppState {
    /// The layout-switch setting of the active keyboard. Disabled when no
    /// keyboard is selected or it has no persistent key.
    #[must_use]
    pub fn current_layout_switch(&self) -> LayoutSwitch {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or_else(LayoutSwitch::default, |key| self.config.layout_switch(key))
    }

    /// The layouts that any keyboard's setting refers to: each device's connect
    /// layout, then its disconnect layout, deduplicated in config key order.
    #[must_use]
    pub fn all_chosen_input_layouts(&self) -> Vec<InputLayoutId> {
        let mut chosen: Vec<InputLayoutId> = Vec::new();
        for setting in self
            .config
            .devices
            .values()
            .filter_map(|device| device.layout_switch.as_ref())
        {
            let disconnect = match setting.on_disconnect {
                DisconnectLayout::Layout(id) => Some(id),
                DisconnectLayout::SystemDefault | DisconnectLayout::Previous => None,
            };
            for id in setting.on_connect.into_iter().chain(disconnect) {
                if !chosen.contains(&id) {
                    chosen.push(id);
                }
            }
        }
        chosen
    }

    /// The Windows input layouts, as last read.
    #[must_use]
    pub fn input_layouts(&self) -> &InputLayoutCatalog {
        &self.input_layouts
    }

    /// Replace the cached layouts. Returns whether they changed, so the caller
    /// only redraws when there is something new to show.
    pub fn set_input_layouts(&mut self, catalog: InputLayoutCatalog) -> bool {
        if self.input_layouts == catalog {
            return false;
        }
        self.input_layouts = catalog;
        true
    }

    /// Read the Windows layouts into the cache, and report whether they
    /// changed. Called at startup and when the main window becomes active.
    pub(crate) fn refresh_input_layouts(cx: &mut App) -> bool {
        let chosen = AppState::try_read(cx)
            .map(AppState::all_chosen_input_layouts)
            .unwrap_or_default();
        let catalog = InputLayoutCatalog::read_system(&chosen);
        Self::update(cx, |state, _cx| state.set_input_layouts(catalog))
    }

    /// Turn the layout switch on or off for the active keyboard.
    pub fn commit_layout_switch_enabled(&mut self, enabled: bool) -> StateEvents {
        self.edit_current_layout_switch(|setting| setting.enabled = enabled)
    }

    /// Choose the layout to switch to when the active keyboard connects, or
    /// `None` to switch nothing on connect.
    pub fn commit_layout_on_connect(&mut self, layout: Option<InputLayoutId>) -> StateEvents {
        self.edit_current_layout_switch(|setting| setting.on_connect = layout)
    }

    /// Choose the layout to return to when the active keyboard disconnects.
    pub fn commit_layout_on_disconnect(&mut self, layout: DisconnectLayout) -> StateEvents {
        self.edit_current_layout_switch(|setting| setting.on_disconnect = layout)
    }

    /// Apply `edit` to the active keyboard's layout-switch setting, persist it,
    /// and reload the agent. Writes nothing when the value does not change, and
    /// does nothing when no device is selected or it has no persistent key.
    fn edit_current_layout_switch(&mut self, edit: impl FnOnce(&mut LayoutSwitch)) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            debug!("no persistent device key — layout switch change ignored");
            return events;
        };
        let changed = self.config.edit(|config| {
            let before = config.layout_switch(&key);
            let mut after = before.clone();
            edit(&mut after);
            if after == before {
                return false;
            }
            config.set_layout_switch(&key, after);
            true
        });
        if changed {
            self.persist_and_reload("layout switch");
        }
        events
    }
}
