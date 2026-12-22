//! Microphone privacy settings: which microphones the "Mute Microphone" action
//! acts on, and how its on-screen notice behaves.
//!
//! Nothing here touches the operating system. The agent applies the mute
//! through `openlogi-hook`; these types only describe the setting.

use std::path::PathBuf;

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

/// What the OpenLogi Camera shows while the real camera is off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraPlaceholder {
    /// The last picture the real camera gave.
    #[default]
    LastFrame,
    /// The image the user chose.
    Image,
    /// A black picture.
    Black,
}

/// What stands in for the last picture when there is none yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceholderFallback {
    /// A black picture.
    #[default]
    Black,
    /// The image the user chose, or black when none is chosen.
    Image,
}

/// How a chosen image is fitted into the frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    /// Scale the image to cover the frame and crop its centre.
    #[default]
    Fill,
    /// Scale the image to fit inside the frame and pad the rest with black.
    Whole,
}

/// The OpenLogi Camera: what it shows while the real camera is off.
///
/// Plain values come before the tables so the TOML writer accepts the order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VirtualCameraSettings {
    /// Whether the OpenLogi Camera is offered to apps. **Off by default.**
    pub enabled: bool,
    /// What is shown while the real camera is off. **The last image by default.**
    pub placeholder: CameraPlaceholder,
    /// What stands in when there is no last image yet. **Black by default.**
    pub fallback: PlaceholderFallback,
    /// How the chosen image is fitted. **Fill by default.**
    pub fit: ImageFit,
    /// The image file the user chose (PNG or JPEG). `None` by default.
    pub image: Option<PathBuf>,
    /// The physical camera shown while it is on. `None` means the first one listed.
    pub source: Option<ChosenCamera>,
}

impl VirtualCameraSettings {
    /// `skip_serializing_if` helper: true when nothing diverges from the default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

impl Default for VirtualCameraSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            placeholder: CameraPlaceholder::LastFrame,
            fallback: PlaceholderFallback::Black,
            fit: ImageFit::Fill,
            image: None,
            source: None,
        }
    }
}

/// Microphone and camera privacy settings.
///
/// All fields are `#[serde(default)]` so an old config file keeps the default
/// for every field it predates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent on/off user preferences, not a state machine"
)]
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
    /// Whether the agent tells the user when a program uses a camera, and keeps a
    /// list of those uses on this computer. **Off by default.**
    pub camera_use: bool,
    /// The OpenLogi Camera: what it shows while the real camera is off.
    /// Off by default.
    #[serde(default, skip_serializing_if = "VirtualCameraSettings::is_default")]
    pub virtual_camera: VirtualCameraSettings,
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
            camera_use: false,
            virtual_camera: VirtualCameraSettings::default(),
        }
    }
}
