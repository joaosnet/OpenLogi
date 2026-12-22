//! Per-keyboard Windows input-layout switching: which installed layout to
//! switch to when the keyboard connects, and what to return to when it leaves.
//!
//! Nothing here touches the operating system. The agent performs the switch
//! through `openlogi-hook`; these types only describe the setting.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// One Windows input layout: the 32-bit `HKL` value (low word = language id,
/// high word = layout handle). Stable for an installed layout across restarts.
///
/// The text form is exactly eight hex digits, e.g. `04090409` or `f0100416`.
/// Parsing accepts either case; formatting always writes lowercase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InputLayoutId(u32);

impl InputLayoutId {
    /// Wraps a raw `HKL` value.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw `HKL` value.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// The language identifier (LCID): the low word of the `HKL`.
    #[must_use]
    pub fn language_id(self) -> u16 {
        u16::try_from(self.0 & 0xFFFF).unwrap_or_default()
    }
}

impl fmt::Display for InputLayoutId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:08x}", self.0)
    }
}

/// Text that is not eight hex digits, so it names no input layout.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid input layout {0:?}: expected 8 hex digits, such as \"04090409\"")]
pub struct ParseInputLayoutError(String);

impl FromStr for InputLayoutId {
    type Err = ParseInputLayoutError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || ParseInputLayoutError(value.to_owned());
        // `from_str_radix` also accepts a leading sign, so check the digits first.
        if value.len() != 8 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        u32::from_str_radix(value, 16)
            .map(Self)
            .map_err(|_| invalid())
    }
}

impl TryFrom<String> for InputLayoutId {
    type Error = ParseInputLayoutError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<InputLayoutId> for String {
    fn from(id: InputLayoutId) -> Self {
        id.to_string()
    }
}

/// Which layout to return to when the keyboard leaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum DisconnectLayout {
    /// The user's Windows default layout, read from Windows when the keyboard
    /// leaves. Serialized as `default`.
    #[default]
    SystemDefault,
    /// The layout that was active right before the connect switch. Serialized
    /// as `previous`.
    Previous,
    /// One specific installed layout, serialized as its eight hex digits.
    Layout(InputLayoutId),
}

/// Text that names neither `default`, `previous`, nor an input layout.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid disconnect layout {0:?}: expected \"default\", \"previous\", or 8 hex digits")]
pub struct ParseDisconnectLayoutError(String);

impl FromStr for DisconnectLayout {
    type Err = ParseDisconnectLayoutError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "default" => Ok(Self::SystemDefault),
            "previous" => Ok(Self::Previous),
            hex => hex
                .parse()
                .map(Self::Layout)
                .map_err(|_| ParseDisconnectLayoutError(value.to_owned())),
        }
    }
}

impl TryFrom<String> for DisconnectLayout {
    type Error = ParseDisconnectLayoutError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<DisconnectLayout> for String {
    fn from(layout: DisconnectLayout) -> Self {
        match layout {
            DisconnectLayout::SystemDefault => "default".to_owned(),
            DisconnectLayout::Previous => "previous".to_owned(),
            DisconnectLayout::Layout(id) => id.to_string(),
        }
    }
}

/// A keyboard's layout-switch setting. The default is disabled, so a device
/// with no setting, or the default one, writes no `layout_switch` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutSwitch {
    /// Whether the switch runs at all.
    #[serde(default)]
    pub enabled: bool,
    /// The layout to switch to when the keyboard connects. `None` means
    /// nothing happens on connect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_connect: Option<InputLayoutId>,
    /// The layout to return to when the keyboard leaves.
    #[serde(default)]
    pub on_disconnect: DisconnectLayout,
}

#[cfg(test)]
mod tests {
    use super::{DisconnectLayout, InputLayoutId, LayoutSwitch};

    #[test]
    fn layout_id_text_is_eight_lowercase_hex_digits() {
        let id: InputLayoutId = "04090409".parse().expect("valid");
        assert_eq!(id.raw(), 0x0409_0409);
        assert_eq!(id.to_string(), "04090409");
        assert_eq!(id.language_id(), 0x0409);

        let upper: InputLayoutId = "F0100416".parse().expect("any case is accepted");
        assert_eq!(upper, InputLayoutId::from_raw(0xF010_0416));
        assert_eq!(upper.to_string(), "f0100416", "written lowercase");
    }

    #[test]
    fn layout_id_rejects_wrong_length_and_non_hex() {
        for bad in [
            "",
            "0409",
            "040904090",
            "0409040g",
            "0x040904",
            " 04090409",
            "+4090409",
        ] {
            assert!(bad.parse::<InputLayoutId>().is_err(), "{bad:?} must fail");
        }
    }

    #[test]
    fn disconnect_layout_strings() {
        assert_eq!(
            "default".parse::<DisconnectLayout>(),
            Ok(DisconnectLayout::SystemDefault)
        );
        assert_eq!(
            "previous".parse::<DisconnectLayout>(),
            Ok(DisconnectLayout::Previous)
        );
        let id = InputLayoutId::from_raw(0x0409_0409);
        assert_eq!(
            "00000409".parse::<DisconnectLayout>(),
            Ok(DisconnectLayout::Layout(InputLayoutId::from_raw(0x409)))
        );
        assert_eq!(String::from(DisconnectLayout::Layout(id)), "04090409");
        assert_eq!(String::from(DisconnectLayout::SystemDefault), "default");
        assert_eq!(String::from(DisconnectLayout::Previous), "previous");
        assert_eq!("Default".parse::<DisconnectLayout>().ok(), None);
        assert_eq!("".parse::<DisconnectLayout>().ok(), None);
    }

    #[test]
    fn layout_switch_defaults_to_disabled_system_default() {
        let off = LayoutSwitch::default();
        assert!(!off.enabled);
        assert_eq!(off.on_connect, None);
        assert_eq!(off.on_disconnect, DisconnectLayout::SystemDefault);
    }
}
