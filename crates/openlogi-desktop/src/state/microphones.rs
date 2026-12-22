//! The microphones Windows reports, for the Privacy page's per-microphone
//! choices. The read blocks while Core Audio enumerates devices, so it runs on
//! the background executor and only the finished list is stored here.

#[cfg(not(test))]
use gpui::App;
use openlogi_core::config::ChosenMicrophone;
use openlogi_hook::{Microphone, MicrophoneConnection};
#[cfg(not(test))]
use tracing::debug;

use super::events::StateEvents;
use super::{AppState, StateEvent};

/// Whether a listed microphone is attached right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicrophoneStatus {
    /// Windows reports the microphone as present.
    Connected,
    /// The microphone was chosen earlier but is not attached now.
    Disconnected,
}

/// One line of the Privacy page's microphone list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicrophoneRow {
    /// Windows endpoint id, the key the choice is stored under.
    pub id: String,
    /// The name shown to the user.
    pub name: String,
    /// Whether the microphone is attached.
    pub status: MicrophoneStatus,
    /// Whether the user chose this microphone to be muted.
    pub chosen: bool,
}

/// Build the Privacy page's rows: every microphone in `catalog` in its order,
/// then each chosen microphone that is missing from the catalog as disconnected,
/// under the name it was stored with.
#[must_use]
pub fn microphone_rows(catalog: &[Microphone], chosen: &[ChosenMicrophone]) -> Vec<MicrophoneRow> {
    let mut rows: Vec<MicrophoneRow> = catalog
        .iter()
        .map(|microphone| MicrophoneRow {
            id: microphone.id.clone(),
            name: microphone.name.clone(),
            status: match microphone.connection {
                MicrophoneConnection::Connected { .. } => MicrophoneStatus::Connected,
                MicrophoneConnection::Disconnected => MicrophoneStatus::Disconnected,
            },
            chosen: chosen.iter().any(|choice| choice.id == microphone.id),
        })
        .collect();
    rows.extend(
        chosen
            .iter()
            .filter(|choice| !catalog.iter().any(|microphone| microphone.id == choice.id))
            .map(|choice| MicrophoneRow {
                id: choice.id.clone(),
                name: choice.name.clone(),
                status: MicrophoneStatus::Disconnected,
                chosen: true,
            }),
    );
    rows
}

impl AppState {
    /// The microphones Windows reported at the last read.
    #[must_use]
    pub fn microphones(&self) -> &[Microphone] {
        &self.microphones
    }

    /// Replace the stored microphone list. Returns the settings event only when
    /// the list changed, so an unchanged read does not redraw Settings.
    pub fn set_microphones(&mut self, microphones: Vec<Microphone>) -> StateEvents {
        if self.microphones == microphones {
            return StateEvents::none();
        }
        self.microphones = microphones;
        StateEvent::SettingsChanged.into()
    }

    /// Read the microphones off the UI thread, then store the result. Called when
    /// the Settings window opens and each time it becomes active.
    #[cfg(not(test))]
    pub(crate) fn refresh_microphones(cx: &mut App) {
        let read = cx
            .background_executor()
            .spawn(async { openlogi_hook::microphones() });
        cx.spawn(async move |cx| {
            let microphones = read.await;
            debug!(count = microphones.len(), "microphone list read");
            cx.update(|cx| AppState::apply(cx, |state| state.set_microphones(microphones)));
        })
        .detach();
    }
}
