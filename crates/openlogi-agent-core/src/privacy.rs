//! The combined privacy action: one press turns the selected microphones and
//! cameras off, or on, together.
//!
//! The two halves are the microphone service and the camera service. Each is
//! asked to switch quietly, and this module posts the one notice that names
//! both.

use openlogi_hook::{CameraPower, MuteState};
use openlogi_ipc::NoticeKind;

use crate::cameras::{CameraSwitch, SwitchOutcome};
use crate::microphones::{MicrophoneMute, ToggleOutcome};
use crate::notices::{NoticeLife, NoticeSlot};
use crate::observable::ObservableState;

/// Whose press a switch answers, which decides the notice it posts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    /// A press of the action itself: posts its own notice.
    Own,
    /// One half of a combined action: the combined action posts the notice.
    Quiet,
}

/// What one combined press did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CombinedOutcome {
    /// The selected microphones and cameras are now off.
    Off,
    /// The selected microphones and cameras are now on.
    On,
    /// Neither a connected microphone nor a connected camera matches the settings.
    NoTargets,
    /// One of the halves could not be switched; the other half's state is shown.
    Failed,
}

/// Turns the selected microphones and cameras off, or on, as one press.
///
/// The goal is off when any selected microphone is live or any selected camera
/// is on; otherwise it is on. Blocking: call from a blocking thread.
pub fn toggle_microphones_and_cameras(
    microphones: &MicrophoneMute,
    cameras: &CameraSwitch,
    observable: &ObservableState,
) -> CombinedOutcome {
    let (settings, language) = microphones.configured();
    let microphone_condition = microphones.condition();
    let camera_condition = cameras.condition();
    if microphone_condition.is_none() && camera_condition.is_none() {
        return CombinedOutcome::NoTargets;
    }
    let goal_off =
        microphone_condition == Some(MuteState::Live) || camera_condition == Some(CameraPower::On);

    let microphone_outcome = microphone_condition.map(|_| {
        let wanted = if goal_off {
            MuteState::Muted
        } else {
            MuteState::Live
        };
        microphones.switch(Some(wanted), Voice::Quiet)
    });
    let camera_outcome = camera_condition.map(|_| {
        let wanted = if goal_off {
            CameraPower::Off
        } else {
            CameraPower::On
        };
        cameras.switch(Some(wanted), Voice::Quiet)
    });

    let microphone_failed = microphone_outcome == Some(ToggleOutcome::Failed);
    let camera_failed = camera_outcome == Some(SwitchOutcome::Failed);
    if microphone_failed || camera_failed {
        if microphone_outcome.is_some() && !microphone_failed {
            microphones.announce_condition();
        }
        if camera_outcome.is_some() && !camera_failed {
            cameras.announce_condition();
        }
        return CombinedOutcome::Failed;
    }

    if microphone_outcome.is_none() || camera_outcome.is_none() {
        // One half had nothing to switch: its own state is the notice.
        if microphone_outcome.is_some() {
            microphones.announce_condition();
        }
        if camera_outcome.is_some() {
            cameras.announce_condition();
        }
    } else if settings.notices && !(settings.keep_notice && goal_off) {
        let microphone_names = microphones.target_names();
        let camera_names = cameras.target_names();
        let kind = if goal_off {
            NoticeKind::MicrophonesAndCamerasOff {
                microphones: microphone_names,
                cameras: camera_names,
            }
        } else {
            NoticeKind::MicrophonesAndCamerasOn {
                microphones: microphone_names,
                cameras: camera_names,
            }
        };
        observable
            .notices()
            .put(NoticeSlot::Privacy, NoticeLife::Timed, kind, language);
    }

    if goal_off {
        CombinedOutcome::Off
    } else {
        CombinedOutcome::On
    }
}
