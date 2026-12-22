//! The camera uses the agent recorded, for the list on the Privacy page.

use openlogi_ipc::{CameraUse, CameraUseReport, CameraUsesNotCleared};

use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::services::ipc::{ClearCameraUses, ReadCameraUses};

/// What is known of the agent's list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CameraUseList {
    /// The agent has not answered yet.
    #[default]
    Unread,
    /// No agent answered the last read. An older list is not kept: it could show a use
    /// that ended as still going on.
    Unavailable,
    /// The agent's last answer.
    Read(CameraUseReport),
}

/// The list as the Privacy page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraUsesView {
    /// The agent's list.
    pub list: CameraUseList,
    /// Whether the last attempt to clear the list failed.
    pub clear_failed: bool,
}

impl CameraUsesView {
    /// The recorded uses, newest first. Empty while the list is not known.
    #[must_use]
    pub fn uses(&self) -> &[CameraUse] {
        match &self.list {
            CameraUseList::Read(report) => &report.uses,
            CameraUseList::Unread | CameraUseList::Unavailable => &[],
        }
    }
}

impl AppState {
    /// The camera uses as last asked of the agent.
    #[must_use]
    pub fn camera_uses(&self) -> &CameraUsesView {
        &self.camera_uses
    }

    /// Store the agent's answer to a read, `None` when no agent answered.
    pub fn set_camera_uses(&mut self, answer: Option<CameraUseReport>) -> StateEvents {
        let clear_failed = self.camera_uses.clear_failed;
        self.show_camera_uses(CameraUsesView {
            list: answer.map_or(CameraUseList::Unavailable, CameraUseList::Read),
            clear_failed,
        })
    }

    /// Store the agent's answer to a clear. A refusal keeps the list and says so until
    /// the next attempt.
    pub fn finish_camera_uses_clear(
        &mut self,
        answer: Result<CameraUseReport, CameraUsesNotCleared>,
    ) -> StateEvents {
        let next = match answer {
            Ok(report) => CameraUsesView {
                list: CameraUseList::Read(report),
                clear_failed: false,
            },
            Err(CameraUsesNotCleared) => CameraUsesView {
                list: self.camera_uses.list.clone(),
                clear_failed: true,
            },
        };
        self.show_camera_uses(next)
    }

    /// Returns the settings event only when something changed, so an unchanged read does
    /// not redraw Settings.
    fn show_camera_uses(&mut self, next: CameraUsesView) -> StateEvents {
        if self.camera_uses == next {
            return StateEvents::none();
        }
        self.camera_uses = next;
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
        self.show_camera_uses(CameraUsesView {
            list: self.camera_uses.list.clone(),
            clear_failed: false,
        })
    }
}
