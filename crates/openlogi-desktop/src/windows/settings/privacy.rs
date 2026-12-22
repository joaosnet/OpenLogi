//! Privacy settings page: which microphones and cameras the mute and turn-off
//! actions affect, the devices chosen for them, camera permission, and the
//! notice behaviour. Windows only, because only Windows can mute or switch
//! them off.

use gpui::{
    Anchor, App, Context, InteractiveElement as _, ParentElement, SharedString, Styled as _, Window,
};
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::switch::Switch;
use openlogi_core::config::{
    CameraTargets, ChosenCamera, ChosenMicrophone, MicrophoneTargets, PrivacySettings,
};
use openlogi_hook::CameraPermission;

use super::AppState;
use crate::state::{
    CameraPermissionRequest, CameraRow, CameraStatus, ChoiceStatus, MicrophoneRow,
    MicrophoneStatus, camera_rows, microphone_rows,
};
use crate::ui::components::control_button;

/// Whether a device list has anything to show. An empty list gets a row that
/// explains why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceListing {
    /// At least one device is listed.
    Listed,
    /// No device is listed.
    Empty,
}

/// What the Privacy page shows, read from the state when the page is built.
struct PrivacyView {
    /// The saved privacy settings.
    privacy: PrivacySettings,
    /// The microphones, as the chosen list shows them.
    microphones: Vec<MicrophoneRow>,
    /// The cameras: the connected ones, then the chosen ones not connected.
    cameras: Vec<CameraRow>,
    /// The camera permission read at the last camera read.
    camera_access: CameraPermission,
}

impl PrivacyView {
    /// Read the view from the state. Without a state yet, the defaults show.
    fn read(cx: &App) -> Self {
        AppState::try_read(cx).map_or_else(
            || Self {
                privacy: PrivacySettings::default(),
                microphones: Vec::new(),
                cameras: Vec::new(),
                camera_access: CameraPermission::default(),
            },
            |state| {
                let privacy = state.app_settings().privacy.clone();
                Self {
                    microphones: microphone_rows(state.microphones(), &privacy.chosen_microphones),
                    cameras: camera_rows(
                        state.cameras(),
                        &privacy.chosen_cameras,
                        state.camera_access(),
                    ),
                    camera_access: state.camera_access().clone(),
                    privacy,
                }
            },
        )
    }
}

/// The Privacy page, built from the state as it is now. The settings view
/// renders again when the state changes, so the rows follow every change.
pub(super) fn privacy_page(cx: &App) -> SettingPage {
    let view = PrivacyView::read(cx);

    let mut microphones = SettingGroup::new()
        .title(tr!("privacy.microphones"))
        .item(mute_item(listing_of(&view.microphones)));
    if view.privacy.microphones == MicrophoneTargets::Chosen {
        for (index, row) in view.microphones.iter().cloned().enumerate() {
            microphones = microphones.item(microphone_item(index, row));
        }
    }

    let cameras = cameras_group(&view);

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
        .group(cameras)
        .group(behavior)
}

/// Whether a device list has anything to show.
fn listing_of<T>(devices: &[T]) -> DeviceListing {
    if devices.is_empty() {
        DeviceListing::Empty
    } else {
        DeviceListing::Listed
    }
}

/// The mute choice: all microphones, the Windows default, or only the chosen
/// ones. With no microphone to show, the row explains why.
fn mute_item(listing: DeviceListing) -> SettingItem {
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
    match listing {
        DeviceListing::Empty => item.description(tr!("privacy.no_microphones")),
        DeviceListing::Listed => item,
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
                        let status = if *checked {
                            ChoiceStatus::Chosen
                        } else {
                            ChoiceStatus::NotChosen
                        };
                        AppState::apply(cx, |state| {
                            state.commit_microphone_chosen(&choice, status)
                        });
                    }),
            )
        }),
    )
    .description(description)
}

/// The Cameras group: the turn-off choice, the camera rows, and the permission
/// row. In "all cameras" only the cameras the permission does not cover yet get
/// a row, so the user can allow them.
fn cameras_group(view: &PrivacyView) -> SettingGroup {
    let targets = view.privacy.cameras;
    let mut group = SettingGroup::new()
        .title(tr!("privacy.cameras"))
        .item(camera_turn_off_item(listing_of(&view.cameras)));
    for (index, row) in view.cameras.iter().cloned().enumerate() {
        if targets == CameraTargets::Chosen || needs_allow(&row, &view.camera_access) {
            group = group.item(camera_item(index, row, targets, &view.camera_access));
        }
    }
    group.item(camera_permission_item(&view.camera_access))
}

/// Whether a camera is connected, not covered by the permission, and the
/// permission is given, so the user can allow it from this page.
fn needs_allow(row: &CameraRow, access: &CameraPermission) -> bool {
    row.status == CameraStatus::Connected && !row.allowed && access.is_given()
}

/// The camera choice: all cameras, or only the chosen ones. With no camera to
/// show, the row explains why.
fn camera_turn_off_item(listing: DeviceListing) -> SettingItem {
    let item = SettingItem::new(
        tr!("privacy.turn_off"),
        SettingField::render(move |_, _, cx| {
            let current = AppState::try_read(cx).map_or(CameraTargets::All, |state| {
                state.app_settings().privacy.cameras
            });
            gpui::div()
                .debug_selector(|| "privacy-camera-turn-off".into())
                .child(
                    control_button("privacy-camera-turn-off-button")
                        .label(camera_targets_label(current))
                        .dropdown_menu_with_anchor(Anchor::TopRight, camera_menu(current)),
                )
        }),
    );
    match listing {
        DeviceListing::Empty => item.description(tr!("privacy.no_cameras")),
        DeviceListing::Listed => item,
    }
}

/// The two camera choices, the current one checked.
fn camera_menu(
    current: CameraTargets,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        [CameraTargets::All, CameraTargets::Chosen]
            .into_iter()
            .fold(menu, |menu, target| {
                menu.item(
                    PopupMenuItem::new(camera_targets_label(target))
                        .checked(current == target)
                        .on_click(move |_, _, cx| {
                            AppState::apply(cx, |state| state.commit_camera_targets(target));
                        }),
                )
            })
    }
}

/// The name of a camera choice, as the dropdown and its menu show it.
fn camera_targets_label(target: CameraTargets) -> SharedString {
    match target {
        CameraTargets::All => tr!("privacy.all_cameras"),
        CameraTargets::Chosen => tr!("privacy.only_chosen_cameras"),
    }
}

/// One camera row. In "only the chosen ones" it has a switch for whether the
/// camera is turned off with the rest. A connected camera the permission does
/// not cover gets an allow button, which requests the permission for it alone.
fn camera_item(
    index: usize,
    row: CameraRow,
    targets: CameraTargets,
    access: &CameraPermission,
) -> SettingItem {
    let allow = needs_allow(&row, access);
    let description = if allow {
        tr!("privacy.camera_new")
    } else {
        match row.status {
            CameraStatus::Connected => tr!("privacy.camera_connected"),
            CameraStatus::Disconnected => tr!("privacy.camera_disconnected"),
        }
    };
    let show_switch = targets == CameraTargets::Chosen;
    let chosen = row.chosen;
    let choice = ChosenCamera {
        id: row.id,
        name: row.name.clone(),
    };
    SettingItem::new(
        SharedString::from(row.name),
        SettingField::render(move |_, _, _| {
            let mut field = gpui::div().flex().gap_2();
            if show_switch {
                field = field.child(camera_switch(index, &choice, chosen));
            }
            if allow {
                field = field.child(allow_camera_button(index, choice.id.clone()));
            }
            field
        }),
    )
    .description(description)
}

/// The switch that chooses one camera for the "only the chosen ones" list.
fn camera_switch(index: usize, choice: &ChosenCamera, chosen: bool) -> gpui::Div {
    let choice = choice.clone();
    gpui::div()
        .debug_selector(move || format!("privacy-camera-{index}"))
        .child(
            Switch::new(format!("privacy-camera-switch-{index}"))
                .accessibility_label(choice.name.clone())
                .checked(chosen)
                .on_click(move |checked: &bool, _, cx| {
                    let status = if *checked {
                        ChoiceStatus::Chosen
                    } else {
                        ChoiceStatus::NotChosen
                    };
                    AppState::apply(cx, |state| state.commit_camera_chosen(&choice, status));
                }),
        )
}

/// The button that asks for the permission for one camera.
fn allow_camera_button(index: usize, id: String) -> gpui::Div {
    gpui::div()
        .debug_selector(move || format!("privacy-camera-allow-{index}"))
        .child(
            control_button(format!("privacy-camera-allow-button-{index}"))
                .label(tr!("privacy.allow"))
                .on_click(move |_, _, cx| {
                    AppState::request_camera_permission(
                        cx,
                        CameraPermissionRequest::OneCamera(id.clone()),
                    );
                }),
        )
}

/// The camera permission row. Without the permission it offers to allow cameras
/// in general; with it, it offers to remove the permission.
fn camera_permission_item(access: &CameraPermission) -> SettingItem {
    if access.is_given() {
        permission_row(
            tr!("privacy.camera_permission_given"),
            tr!("privacy.remove"),
            || CameraPermissionRequest::Remove,
        )
    } else {
        permission_row(
            tr!("privacy.camera_permission_needed"),
            tr!("privacy.allow"),
            || CameraPermissionRequest::AllCameras,
        )
    }
}

/// A permission row: its explanation, and one button whose request `request`
/// builds.
fn permission_row(
    description: SharedString,
    label: SharedString,
    request: fn() -> CameraPermissionRequest,
) -> SettingItem {
    SettingItem::new(
        tr!("privacy.camera_permission"),
        SettingField::render(move |_, _, _| {
            gpui::div()
                .debug_selector(|| "privacy-camera-permission".into())
                .child(
                    control_button("privacy-camera-permission-button")
                        .label(label.clone())
                        .on_click(move |_, _, cx| {
                            AppState::request_camera_permission(cx, request());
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
    use openlogi_core::config::{CameraTargets, ChosenMicrophone, Config, MicrophoneTargets};
    use openlogi_hook::{
        CameraConnection, CameraPermission, CameraPower, Microphone, MicrophoneConnection,
        MuteState, SystemCamera, camera_key,
    };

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

    fn camera(id: &str, name: &str, connected: bool) -> SystemCamera {
        SystemCamera {
            id: id.to_owned(),
            name: name.to_owned(),
            connection: if connected {
                CameraConnection::Connected {
                    power: CameraPower::On,
                }
            } else {
                CameraConnection::Disconnected
            },
        }
    }

    /// A permission that covers exactly the listed camera ids.
    fn permission(ids: &[&str]) -> CameraPermission {
        CameraPermission {
            cameras: ids.iter().map(|id| camera_key(id)).collect(),
        }
    }

    /// Opens Settings on the Privacy page in a window 1600 pixels tall, with the
    /// cameras, the permission, and the camera choice injected. No camera is read.
    fn open_privacy(
        cx: &mut TestAppContext,
        cameras: Vec<SystemCamera>,
        access: CameraPermission,
        targets: CameraTargets,
    ) -> VisualTestContext {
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
            AppState::apply(cx, |state| state.set_system_cameras(cameras, access));
            AppState::apply(cx, |state| state.commit_camera_targets(targets));
        });

        let handle = cx.open_window(size(px(920.), px(1600.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(SettingsPage::Privacy, window, cx));
            gpui_kit::component::Root::new(settings, window, cx)
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_resize(size(px(920.), px(1600.)));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual
    }

    /// Without the camera permission, a connected camera has no allow button and
    /// the permission row offers to allow cameras.
    #[gpui::test]
    fn without_the_camera_permission_only_the_permission_row_offers_to_allow(
        cx: &mut TestAppContext,
    ) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let mut visual = open_privacy(
            cx,
            vec![camera("a", "Webcam", true)],
            CameraPermission::default(),
            CameraTargets::Chosen,
        );

        assert!(visual.debug_bounds("privacy-camera-turn-off").is_some());
        assert!(visual.debug_bounds("privacy-camera-0").is_some());
        assert!(visual.debug_bounds("privacy-camera-allow-0").is_none());
        assert!(visual.debug_bounds("privacy-camera-permission").is_some());
    }

    /// With the permission given, a connected camera it does not cover gets an
    /// allow button in both modes. In "all cameras", covered cameras get no row.
    #[gpui::test]
    fn with_the_camera_permission_a_camera_not_covered_gets_an_allow_button(
        cx: &mut TestAppContext,
    ) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let mut visual = open_privacy(
            cx,
            vec![camera("a", "Webcam", true), camera("b", "Dock cam", true)],
            permission(&["a"]),
            CameraTargets::All,
        );

        assert!(visual.debug_bounds("privacy-camera-allow-1").is_some());
        assert!(visual.debug_bounds("privacy-camera-allow-0").is_none());
        assert!(visual.debug_bounds("privacy-camera-0").is_none());
        assert!(visual.debug_bounds("privacy-camera-permission").is_some());

        visual.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.commit_camera_targets(CameraTargets::Chosen)
            });
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));

        assert!(visual.debug_bounds("privacy-camera-0").is_some());
        assert!(visual.debug_bounds("privacy-camera-1").is_some());
        assert!(visual.debug_bounds("privacy-camera-allow-1").is_some());
        assert!(visual.debug_bounds("privacy-camera-allow-0").is_none());
    }
}
