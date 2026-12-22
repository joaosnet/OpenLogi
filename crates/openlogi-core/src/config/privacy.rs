//! Microphone privacy settings: which microphones the "Mute Microphone" action
//! acts on, and how its on-screen notice behaves.
//!
//! Nothing here touches the operating system. The agent applies the mute
//! through `openlogi-hook`; these types only describe the setting.

use serde::{Deserialize, Serialize};

/// Which microphones the mute action acts on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicrophoneTargets {
    /// Every connected microphone.
    #[default]
    All,
    /// The microphone Windows uses by default.
    SystemDefault,
    /// Only the microphones listed in [`PrivacySettings::chosen_microphones`].
    Chosen,
}

/// One microphone the user chose, kept with its name so it can still be listed
/// while it is disconnected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChosenMicrophone {
    /// The endpoint id string Windows gives the microphone. Compared exactly.
    pub id: String,
    /// The friendly name it had when the user chose it.
    pub name: String,
}

/// Which cameras the camera action acts on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraTargets {
    /// Every physical camera listed now.
    #[default]
    All,
    /// Only the cameras listed in [`PrivacySettings::chosen_cameras`].
    Chosen,
}

/// One camera the user chose, kept with its name so it can still be listed
/// while it is unplugged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChosenCamera {
    /// The Windows device instance id of the camera. Compared exactly.
    pub id: String,
    /// The name it had when the user chose it.
    pub name: String,
}

/// Microphone and camera privacy settings.
///
/// All fields are `#[serde(default)]` so an old config file keeps the default
/// for every field it predates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrivacySettings {
    /// Which microphones the mute action acts on. **All by default.**
    pub microphones: MicrophoneTargets,
    /// The microphones picked under [`MicrophoneTargets::Chosen`]. Empty by default.
    pub chosen_microphones: Vec<ChosenMicrophone>,
    /// Which cameras the camera action acts on. **All by default.**
    pub cameras: CameraTargets,
    /// The cameras picked under [`CameraTargets::Chosen`]. Empty by default.
    pub chosen_cameras: Vec<ChosenCamera>,
    /// Whether the mute action shows an on-screen notice. **On by default.**
    pub notices: bool,
    /// Whether the muted notice stays on screen until the microphone is turned
    /// on again. **Off by default.**
    pub keep_notice: bool,
    /// Whether a microphone muted by OpenLogi stays muted after the computer
    /// restarts. **On by default.**
    pub keep_after_restart: bool,
}

impl PrivacySettings {
    /// `skip_serializing_if` helper: true when nothing diverges from the
    /// default, so an untouched config writes no `[app_settings.privacy]` table.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            microphones: MicrophoneTargets::All,
            chosen_microphones: Vec::new(),
            cameras: CameraTargets::All,
            chosen_cameras: Vec::new(),
            notices: true,
            keep_notice: false,
            keep_after_restart: true,
        }
    }
}
