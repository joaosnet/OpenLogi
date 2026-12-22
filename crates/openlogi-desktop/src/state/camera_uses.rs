//! The camera uses the agent recorded, for the list on the Privacy page.

use openlogi_ipc::CameraUse;

use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::services::ipc::{ClearCameraUses, ReadCameraUses};

impl AppState {
    /// The camera uses the agent sent last, newest first.
    #[must_use]
    pub fn camera_uses(&self) -> &[CameraUse] {
        &self.camera_uses
    }

    /// Store the list the agent sent. Returns the settings event only when it changed,
    /// so an unchanged read does not redraw Settings.
    pub fn set_camera_uses(&mut self, uses: Vec<CameraUse>) -> StateEvents {
        if self.camera_uses == uses {
            return StateEvents::none();
        }
        self.camera_uses = uses;
        StateEvent::SettingsChanged.into()
    }

    /// Ask the agent for the recorded uses. The answer arrives as an update.
    pub fn read_camera_uses(&mut self) -> StateEvents {
        self.send_ipc(ReadCameraUses);
        StateEvents::none()
    }

    /// Ask the agent to clear the uses that ended. The list changes only when the
    /// agent answers.
    pub fn clear_camera_uses(&mut self) -> StateEvents {
        self.send_ipc(ClearCameraUses);
        StateEvents::none()
    }
}
