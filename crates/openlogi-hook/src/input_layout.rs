//! Windows input layouts: which are installed, which is the default and which is
//! in use, and a worker that switches between them.
//!
//! Everything here is a no-op on other systems: lists are empty, lookups return
//! `None`, and a switch request is dropped.

use std::time::Duration;

#[cfg(target_os = "windows")]
use std::sync::mpsc::Sender;

use openlogi_core::config::InputLayoutId;

#[cfg(target_os = "windows")]
use crate::windows::input_layout as native;

/// An installed input layout and the name to show for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputLayout {
    /// The layout's stable id (the low 32 bits of its `HKL`).
    pub id: InputLayoutId,
    /// The language and layout names, e.g. "English (United States)".
    pub label: String,
}

/// Every layout installed in Windows, in the order Windows reports them.
#[cfg(target_os = "windows")]
#[must_use]
pub fn installed_input_layouts() -> Vec<InputLayout> {
    native::installed_input_layouts()
}

/// Every layout installed in Windows, in the order Windows reports them.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn installed_input_layouts() -> Vec<InputLayout> {
    Vec::new()
}

/// The layout Windows uses for new windows, read at the time of the call.
#[cfg(target_os = "windows")]
#[must_use]
pub fn default_input_layout() -> Option<InputLayoutId> {
    native::default_input_layout()
}

/// The layout Windows uses for new windows, read at the time of the call.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn default_input_layout() -> Option<InputLayoutId> {
    None
}

/// The layout in use by the focused window's thread.
#[cfg(target_os = "windows")]
#[must_use]
pub fn current_input_layout() -> Option<InputLayoutId> {
    native::current_input_layout()
}

/// The layout in use by the focused window's thread.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn current_input_layout() -> Option<InputLayoutId> {
    None
}

/// The label for a layout. Works for a layout that is not installed too, where
/// it falls back to the hex id.
#[cfg(target_os = "windows")]
#[must_use]
pub fn input_layout_label(id: InputLayoutId) -> String {
    native::input_layout_label(id)
}

/// The label for a layout. On this platform it is just the hex id.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub fn input_layout_label(id: InputLayoutId) -> String {
    format!("{:08x}", id.raw())
}

/// Background worker that performs layout switches. One thread; the newest
/// request wins.
pub struct InputLayoutSwitcher {
    #[cfg(target_os = "windows")]
    sender: Option<Sender<native::SwitchRequest>>,
}

impl InputLayoutSwitcher {
    /// Starts the switch thread. It stops when this value is dropped.
    #[cfg(target_os = "windows")]
    #[must_use]
    pub fn start() -> Self {
        Self {
            sender: native::spawn_worker(),
        }
    }

    /// Starts the switch thread. On this platform it does nothing.
    #[cfg(not(target_os = "windows"))]
    #[must_use]
    pub fn start() -> Self {
        Self {}
    }

    /// Switches to `target` after `delay`. `on_switched` runs once, and only when
    /// the switch was confirmed and the layout really changed. A newer request
    /// replaces a pending one.
    #[cfg(target_os = "windows")]
    pub fn request(
        &self,
        target: InputLayoutId,
        delay: Duration,
        on_switched: Box<dyn FnOnce() + Send>,
    ) {
        if let Some(sender) = &self.sender
            && sender
                .send(native::SwitchRequest {
                    target,
                    delay,
                    on_switched,
                })
                .is_err()
        {
            tracing::warn!("the input layout worker has stopped");
        }
    }

    /// Switches to `target` after `delay`. On this platform it does nothing.
    #[cfg(not(target_os = "windows"))]
    pub fn request(
        &self,
        target: InputLayoutId,
        delay: Duration,
        on_switched: Box<dyn FnOnce() + Send>,
    ) {
        let _ = (target, delay, on_switched);
    }
}
