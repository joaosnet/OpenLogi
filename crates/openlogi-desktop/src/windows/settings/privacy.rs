//! Privacy settings page: which microphones the mute action silences, the
//! microphones chosen for it, and the notice behaviour. Windows only, because
//! only Windows can mute them.

use gpui::{Anchor, App, Context, InteractiveElement as _, ParentElement, SharedString, Window};
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::switch::Switch;
use openlogi_core::config::{ChosenMicrophone, MicrophoneTargets, PrivacySettings};

use super::AppState;
use crate::state::{MicrophoneRow, MicrophoneStatus, microphone_rows};
use crate::ui::components::control_button;

/// The Privacy page, built from the state as it is now. The settings view
/// renders again when the state changes, so the rows follow every change.
pub(super) fn privacy_page(cx: &App) -> SettingPage {
    let (privacy, rows) = AppState::try_read(cx).map_or_else(
        || (PrivacySettings::default(), Vec::new()),
        |state| {
            let privacy = state.app_settings().privacy.clone();
            let rows = microphone_rows(state.microphones(), &privacy.chosen_microphones);
            (privacy, rows)
        },
    );

    let mut microphones = SettingGroup::new()
        .title(tr!("privacy.microphones"))
        .item(mute_item(rows.is_empty()));
    if privacy.microphones == MicrophoneTargets::Chosen {
        for (index, row) in rows.into_iter().enumerate() {
            microphones = microphones.item(microphone_item(index, row));
        }
    }

    let behavior = SettingGroup::new()
        .title(tr!("privacy.behavior"))
        .item(switch_item(
            tr!("privacy.notices"),
            tr!("privacy.notices_description"),
            "privacy-notices-switch",
            |privacy| privacy.notices,
            AppState::commit_privacy_notices,
        ))
        .item(switch_item(
            tr!("privacy.keep_notice"),
            tr!("privacy.keep_notice_description"),
            "privacy-keep-notice-switch",
            |privacy| privacy.keep_notice,
            AppState::commit_privacy_keep_notice,
        ))
        .item(switch_item(
            tr!("privacy.keep_after_restart"),
            tr!("privacy.keep_after_restart_description"),
            "privacy-keep-after-restart-switch",
            |privacy| privacy.keep_after_restart,
            AppState::commit_privacy_keep_after_restart,
        ));

    SettingPage::new(tr!("privacy.title"))
        .icon(Icon::empty().path("action-icons/shield.svg"))
        .resettable(false)
        .group(microphones)
        .group(behavior)
}

/// The mute choice: all microphones, the Windows default, or only the chosen
/// ones. With no microphone to show and none chosen, the row explains why.
fn mute_item(no_microphones: bool) -> SettingItem {
    let item = SettingItem::new(
        tr!("privacy.mute"),
        SettingField::render(move |_, _, cx| {
            let current = AppState::try_read(cx).map_or(MicrophoneTargets::All, |state| {
                state.app_settings().privacy.microphones
            });
            gpui::div().debug_selector(|| "privacy-mute".into()).child(
                control_button("privacy-mute-button")
                    .label(targets_label(current))
                    .dropdown_menu_with_anchor(Anchor::TopRight, mute_menu(current)),
            )
        }),
    );
    if no_microphones {
        item.description(tr!("privacy.no_microphones"))
    } else {
        item
    }
}

/// The three mute choices, the current one checked.
fn mute_menu(
    current: MicrophoneTargets,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        [
            MicrophoneTargets::All,
            MicrophoneTargets::SystemDefault,
            MicrophoneTargets::Chosen,
        ]
        .into_iter()
        .fold(menu, |menu, target| {
            menu.item(
                PopupMenuItem::new(targets_label(target))
                    .checked(current == target)
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| state.commit_microphone_targets(target));
                    }),
            )
        })
    }
}

/// The name of a mute choice, as the dropdown and its menu show it.
fn targets_label(target: MicrophoneTargets) -> SharedString {
    match target {
        MicrophoneTargets::All => tr!("privacy.all_microphones"),
        MicrophoneTargets::SystemDefault => tr!("privacy.windows_default"),
        MicrophoneTargets::Chosen => tr!("privacy.only_chosen"),
    }
}

/// One microphone in the "only the chosen ones" list: its name, whether it is
/// attached, and a switch for whether it is muted with the rest.
fn microphone_item(index: usize, row: MicrophoneRow) -> SettingItem {
    let description = match row.status {
        MicrophoneStatus::Connected => tr!("privacy.microphone_connected"),
        MicrophoneStatus::Disconnected => tr!("privacy.microphone_disconnected"),
    };
    let chosen = row.chosen;
    let choice = ChosenMicrophone {
        id: row.id,
        name: row.name.clone(),
    };
    SettingItem::new(
        SharedString::from(row.name),
        SettingField::render(move |_, _, _| {
            let selector = format!("privacy-microphone-{index}");
            let choice = choice.clone();
            gpui::div().debug_selector(move || selector.clone()).child(
                Switch::new(format!("privacy-microphone-switch-{index}"))
                    .accessibility_label(choice.name.clone())
                    .checked(chosen)
                    .on_click(move |checked: &bool, _, cx| {
                        AppState::apply(cx, |state| {
                            state.commit_microphone_chosen(&choice, *checked)
                        });
                    }),
            )
        }),
    )
    .description(description)
}

/// A switch row whose state is read from the privacy settings and written
/// through `commit`. `selector` is the test hook on the switch.
fn switch_item<R>(
    title: SharedString,
    description: SharedString,
    selector: &'static str,
    read: fn(&PrivacySettings) -> bool,
    commit: fn(&mut AppState, bool) -> R,
) -> SettingItem
where
    R: Into<crate::state::StateEvents> + 'static,
{
    SettingItem::new(
        title.clone(),
        SettingField::render(move |_, _, cx| {
            let enabled =
                AppState::try_read(cx).is_some_and(|state| read(&state.app_settings().privacy));
            gpui::div().debug_selector(move || selector.into()).child(
                Switch::new(selector)
                    .accessibility_label(title.clone())
                    .checked(enabled)
                    .on_click(move |checked: &bool, _, cx| {
                        AppState::apply(cx, |state| commit(state, *checked).into());
                    }),
            )
        }),
    )
    .description(description)
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px, size};
    use openlogi_core::config::{ChosenMicrophone, Config, MicrophoneTargets};
    use openlogi_hook::{Microphone, MicrophoneConnection, MuteState};

    use super::super::{SettingsPage, SettingsView};
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::{AppState, Sources};

    fn microphone(id: &str, name: &str) -> Microphone {
        Microphone {
            id: id.to_owned(),
            name: name.to_owned(),
            connection: MicrophoneConnection::Connected {
                mute: MuteState::Live,
            },
            system_default: false,
        }
    }

    /// With "only the chosen ones" selected, each microphone gets a row, and
    /// clicking its switch adds it to the chosen list. The microphones are
    /// injected, so the test never reads the real devices.
    #[gpui::test]
    fn the_chosen_microphones_are_listed_and_their_switch_chooses_them(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::register_builtin_themes(cx);
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(
                    Config::ephemeral(),
                    &AssetResolver::new(),
                    commands,
                ))
            });
            AppState::set_global(state, cx);
            AppState::apply(cx, |state| {
                state.set_microphones(vec![microphone("a", "Desk"), microphone("b", "Headset")])
            });
            AppState::apply(cx, |state| {
                state.commit_microphone_targets(MicrophoneTargets::Chosen)
            });
        });

        let handle = cx.open_window(size(px(920.), px(1100.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(SettingsPage::Privacy, window, cx));
            gpui_kit::component::Root::new(settings, window, cx)
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_resize(size(px(920.), px(1100.)));
        visual.update(|window, cx| window.draw(cx).clear(cx));

        assert!(visual.debug_bounds("privacy-microphone-0").is_some());
        assert!(visual.debug_bounds("privacy-microphone-1").is_some());

        let bounds = visual
            .debug_bounds("privacy-microphone-1")
            .expect("the second microphone row is drawn");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let chosen = visual.update(|_, cx| {
            AppState::try_read(cx)
                .map(|state| state.app_settings().privacy.chosen_microphones.clone())
        });
        assert_eq!(
            chosen,
            Some(vec![ChosenMicrophone {
                id: "b".to_owned(),
                name: "Headset".to_owned(),
            }])
        );
    }
}
