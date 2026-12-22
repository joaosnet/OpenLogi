//! Pure decisions for switching the Windows input layout, testable on every host.
//!
//! The Win32 glue in `input_layout.rs` reads the registry and the focus, then asks
//! these functions what to do next.

use std::time::Duration;

use openlogi_core::config::InputLayoutId;

/// How often the switch routine re-reads the layout after posting the request.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Total time the routine waits for Windows to confirm one switch.
pub(super) const SWITCH_BUDGET: Duration = Duration::from_secs(30);
/// Posts to one focused window before the routine goes quiet for that window.
pub(super) const POSTS_PER_FOCUS: u32 = 5;

/// Where the name of an `HKL` lives under `Keyboard Layouts` in the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum KlidSource {
    /// The subkey name is already known.
    Direct(String),
    /// The subkey is the one whose `Layout Id` value equals this device layout.
    ByLayoutId(u16),
}

/// Maps the high word of a raw `HKL` to the registry key that names it.
pub(super) fn klid_source(raw: u32) -> KlidSource {
    let high = raw >> 16;
    match high & 0xF000 {
        0xF000 => KlidSource::ByLayoutId(u16::try_from(high & 0x0FFF).unwrap_or_default()),
        0xE000 => KlidSource::Direct(format!("{raw:08x}")),
        _ => KlidSource::Direct(format!("{high:08x}")),
    }
}

/// Parses a `Layout Id` value, which Windows writes as hex text such as `"0010"`.
pub(super) fn parse_layout_id(text: &str) -> Option<u16> {
    u16::from_str_radix(text.trim(), 16).ok()
}

/// Returns the subkey name whose `Layout Id` equals `wanted`, if any.
pub(super) fn find_klid(wanted: u16, subkeys: &[(String, Option<u16>)]) -> Option<String> {
    subkeys
        .iter()
        .find(|(_, layout_id)| *layout_id == Some(wanted))
        .map(|(name, _)| name.clone())
}

/// Builds the label shown for a layout from its language and layout names.
///
/// When one name contains the other (case-insensitive) the longer one is used;
/// otherwise both are joined. With neither name, the raw id is the label.
pub(super) fn compose_label(
    language: Option<&str>,
    layout: Option<&str>,
    id: InputLayoutId,
) -> String {
    let language = language.map(str::trim).filter(|text| !text.is_empty());
    let layout = layout.map(str::trim).filter(|text| !text.is_empty());
    match (language, layout) {
        (Some(language), Some(layout)) => {
            let language_lower = language.to_lowercase();
            let layout_lower = layout.to_lowercase();
            if language_lower.contains(&layout_lower) {
                language.to_owned()
            } else if layout_lower.contains(&language_lower) {
                layout.to_owned()
            } else {
                format!("{language} \u{2014} {layout}")
            }
        }
        (Some(only), None) | (None, Some(only)) => only.to_owned(),
        (None, None) => format!("{:08x}", id.raw()),
    }
}

/// Whether a request starts a switch at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitchStart {
    /// Windows already reports the target layout: nothing to do, no callback.
    AlreadyCurrent,
    /// The target is not installed: give up.
    NotInstalled,
    /// Post the switch request to the windows.
    Switch,
}

/// Decides how a request begins, before anything is posted.
pub(super) fn start_decision(
    target: InputLayoutId,
    current: Option<InputLayoutId>,
    installed: &[InputLayoutId],
) -> SwitchStart {
    if current == Some(target) {
        SwitchStart::AlreadyCurrent
    } else if !installed.contains(&target) {
        SwitchStart::NotInstalled
    } else {
        SwitchStart::Switch
    }
}

/// What the switch routine does after one poll of the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollStep {
    /// Windows reports the target: the switch is confirmed.
    Confirmed,
    /// Post the switch request to the focused window again.
    PostToFocus,
    /// Nothing to send on this poll.
    Wait,
    /// The total budget is spent.
    GiveUp,
}

/// Progress of one switch: the focus being served and the time spent.
#[derive(Debug)]
pub(super) struct SwitchProgress {
    target: InputLayoutId,
    elapsed: Duration,
    focus: Option<usize>,
    posts_to_focus: u32,
}

impl SwitchProgress {
    /// Starts tracking a switch to `target` with no time spent.
    pub(super) fn new(target: InputLayoutId) -> Self {
        Self {
            target,
            elapsed: Duration::ZERO,
            focus: None,
            posts_to_focus: 0,
        }
    }

    /// Advances one poll interval.
    ///
    /// `current` is the layout Windows reports now and `focus` identifies the
    /// focused window (`None` when there is none). A new focused window restarts
    /// the post count.
    pub(super) fn poll(
        &mut self,
        current: Option<InputLayoutId>,
        focus: Option<usize>,
    ) -> PollStep {
        if current == Some(self.target) {
            return PollStep::Confirmed;
        }
        self.elapsed += POLL_INTERVAL;
        if self.elapsed >= SWITCH_BUDGET {
            return PollStep::GiveUp;
        }
        if focus != self.focus {
            self.focus = focus;
            self.posts_to_focus = 0;
        }
        if focus.is_some() && self.posts_to_focus < POSTS_PER_FOCUS {
            self.posts_to_focus += 1;
            PollStep::PostToFocus
        } else {
            PollStep::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: u32) -> InputLayoutId {
        InputLayoutId::from_raw(raw)
    }

    #[test]
    fn ordinary_hkl_names_its_key_by_the_high_word() {
        assert_eq!(
            klid_source(0x0409_0409),
            KlidSource::Direct("00000409".to_owned())
        );
    }

    #[test]
    fn device_layout_hkl_is_looked_up_by_layout_id() {
        assert_eq!(klid_source(0xF010_0416), KlidSource::ByLayoutId(0x0010));
    }

    #[test]
    fn ime_hkl_is_the_whole_value() {
        assert_eq!(
            klid_source(0xE001_0411),
            KlidSource::Direct("e0010411".to_owned())
        );
    }

    #[test]
    fn layout_id_text_is_hex() {
        assert_eq!(parse_layout_id("0010"), Some(0x0010));
        assert_eq!(parse_layout_id(" 00ff "), Some(0x00FF));
        assert_eq!(parse_layout_id("zz"), None);
    }

    #[test]
    fn klid_is_found_by_layout_id() {
        let subkeys = vec![
            ("00000409".to_owned(), Some(0x0000)),
            ("00010416".to_owned(), Some(0x0010)),
            ("00000416".to_owned(), None),
        ];
        assert_eq!(find_klid(0x0010, &subkeys), Some("00010416".to_owned()));
        assert_eq!(find_klid(0x0099, &subkeys), None);
    }

    #[test]
    fn label_keeps_the_longer_name_when_one_contains_the_other() {
        let raw = id(0x0409_0409);
        assert_eq!(
            compose_label(Some("English (United States)"), Some("United States"), raw),
            "English (United States)"
        );
        assert_eq!(
            compose_label(Some("Portuguese"), Some("PORTUGUESE"), raw),
            "Portuguese"
        );
    }

    #[test]
    fn label_joins_two_unrelated_names() {
        assert_eq!(
            compose_label(Some("Portuguese (Brazil)"), Some("ABNT2"), id(0x0416_0416)),
            "Portuguese (Brazil) \u{2014} ABNT2"
        );
    }

    #[test]
    fn label_uses_whichever_name_exists_then_the_hex_id() {
        assert_eq!(
            compose_label(Some("Japanese"), None, id(0x0411_0411)),
            "Japanese"
        );
        assert_eq!(compose_label(None, Some("US"), id(0x0409_0409)), "US");
        assert_eq!(compose_label(Some("  "), None, id(0x0409_0409)), "04090409");
        assert_eq!(compose_label(None, None, id(0x0409_0409)), "04090409");
    }

    #[test]
    fn a_layout_already_current_is_not_switched_to() {
        let target = id(0x0409_0409);
        assert_eq!(
            start_decision(target, Some(target), &[target]),
            SwitchStart::AlreadyCurrent
        );
    }

    #[test]
    fn a_target_that_is_not_installed_is_refused() {
        let target = id(0x0409_0409);
        let other = id(0x0416_0416);
        assert_eq!(
            start_decision(target, Some(other), &[other]),
            SwitchStart::NotInstalled
        );
        assert_eq!(start_decision(target, None, &[target]), SwitchStart::Switch);
    }

    #[test]
    fn confirmation_on_the_first_poll() {
        let target = id(0x0409_0409);
        let mut progress = SwitchProgress::new(target);
        assert_eq!(progress.poll(Some(target), Some(7)), PollStep::Confirmed);
    }

    #[test]
    fn five_posts_to_one_focus_then_silence() {
        let target = id(0x0416_0416);
        let mut progress = SwitchProgress::new(target);
        let other = Some(id(0x0409_0409));
        for _ in 0..POSTS_PER_FOCUS {
            assert_eq!(progress.poll(other, Some(7)), PollStep::PostToFocus);
        }
        assert_eq!(progress.poll(other, Some(7)), PollStep::Wait);
        assert_eq!(progress.poll(other, Some(7)), PollStep::Wait);
    }

    #[test]
    fn a_new_focus_window_restarts_the_post_count() {
        let target = id(0x0416_0416);
        let mut progress = SwitchProgress::new(target);
        let other = Some(id(0x0409_0409));
        for _ in 0..POSTS_PER_FOCUS {
            progress.poll(other, Some(7));
        }
        assert_eq!(progress.poll(other, Some(7)), PollStep::Wait);
        assert_eq!(progress.poll(other, Some(8)), PollStep::PostToFocus);
    }

    #[test]
    fn no_focus_means_no_posts() {
        let target = id(0x0416_0416);
        let mut progress = SwitchProgress::new(target);
        assert_eq!(progress.poll(None, None), PollStep::Wait);
    }

    #[test]
    fn the_total_budget_ends_the_routine() {
        let target = id(0x0416_0416);
        let mut progress = SwitchProgress::new(target);
        let other = Some(id(0x0409_0409));
        let polls = SWITCH_BUDGET.as_millis() / POLL_INTERVAL.as_millis();
        for _ in 1..polls {
            assert_ne!(progress.poll(other, None), PollStep::GiveUp);
        }
        assert_eq!(progress.poll(other, None), PollStep::GiveUp);
        assert_eq!(progress.poll(Some(target), None), PollStep::Confirmed);
    }
}
