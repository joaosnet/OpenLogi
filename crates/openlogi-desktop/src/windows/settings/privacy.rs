//! Privacy settings page: which microphones and cameras the mute and turn-off
//! actions affect, the devices chosen for them, camera permission, the virtual
//! camera's "when the camera is off" choices, and the notice behaviour. Windows
//! only, because only Windows can mute or switch them off.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, TimeZone};
use gpui::{
    Anchor, App, Context, InteractiveElement as _, ObjectFit, ParentElement, PathPromptOptions,
    SharedString, Styled as _, StyledImage as _, Window,
};
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::switch::Switch;
use openlogi_core::config::{
    CameraPlaceholder, CameraTargets, ChosenCamera, ChosenMicrophone, ImageFit, MicrophoneTargets,
    PlaceholderFallback, PrivacySettings, VirtualCameraSettings,
};
use openlogi_hook::{CameraPermission, CameraSourceState};
use openlogi_ipc::{CameraUse, CameraUseEnd, CameraWatch};

use super::AppState;
use crate::state::{
    CameraPermissionRequest, CameraRow, CameraStatus, CameraUseList, CameraUsesView, ChoiceStatus,
    ImageFile, MicrophoneRow, MicrophoneStatus, StateEvents, camera_rows, microphone_rows,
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
    /// Whether the OpenLogi camera source is installed, as the last read found it.
    source: CameraSourceState,
    /// Whether the chosen placeholder image is on disk, as the last check found it.
    image_file: Option<ImageFile>,
    /// The camera uses the agent recorded.
    camera_uses: CameraUsesView,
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
                source: CameraSourceState::NotInstalled,
                image_file: None,
                camera_uses: CameraUsesView::default(),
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
                    source: state.camera_source(),
                    image_file: state.placeholder_image_file(),
                    camera_uses: state.camera_uses().clone(),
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
    let virtual_camera = virtual_camera_group(&view);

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
        .group(virtual_camera)
        .group(camera_use_group(&view.camera_uses))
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

/// The "Camera use" group: the switch, and below it the recorded uses. They stay
/// listed while the switch is off, so they can still be read and cleared.
fn camera_use_group(view: &CameraUsesView) -> SettingGroup {
    let mut group = SettingGroup::new()
        .title(tr!("privacy.camera_use"))
        .item(switch_item(
            tr!("privacy.camera_use_watch"),
            tr!("privacy.camera_use_watch_description"),
            "privacy-camera-use-switch",
            |privacy| privacy.camera_use,
            AppState::commit_privacy_camera_use,
        ))
        .item(camera_use_list_item(view));
    for (index, camera_use) in view.uses().iter().enumerate() {
        group = group.item(camera_use_item(index, camera_use));
    }
    group
}

/// The heading row of the recorded uses, with the button that clears them. The button
/// works only when a use ended, because a use that goes on stays listed.
fn camera_use_list_item(view: &CameraUsesView) -> SettingItem {
    let nothing_to_clear = view
        .uses()
        .iter()
        .all(|camera_use| camera_use.ended == CameraUseEnd::InUse);
    let item = SettingItem::new(
        tr!("privacy.camera_use_list"),
        SettingField::render(move |_, _, _| {
            gpui::div()
                .debug_selector(|| "privacy-camera-use-clear".into())
                .child(
                    control_button("privacy-camera-use-clear-button")
                        .label(tr!("privacy.camera_use_clear"))
                        .disabled(nothing_to_clear)
                        .on_click(|_, _, cx| AppState::apply(cx, AppState::clear_camera_uses)),
                )
        }),
    );
    match camera_use_list_note(view) {
        Some(note) => item.description(note),
        None => item,
    }
}

/// What the heading row says about the list: first what went wrong, then that watching
/// has not started yet, then that the list is empty.
fn camera_use_list_note(view: &CameraUsesView) -> Option<SharedString> {
    match &view.list {
        CameraUseList::Unavailable => Some(tr!("privacy.camera_use_unavailable")),
        CameraUseList::Unread | CameraUseList::Read(_) if view.clear_failed => {
            Some(tr!("privacy.camera_use_clear_failed"))
        }
        CameraUseList::Read(report) if report.watch == CameraWatch::Unavailable => {
            Some(tr!("privacy.camera_use_unwatched"))
        }
        CameraUseList::Read(report) if report.watch == CameraWatch::Starting => {
            Some(tr!("privacy.camera_use_starting"))
        }
        CameraUseList::Read(report) if report.uses.is_empty() => {
            Some(tr!("privacy.camera_use_empty"))
        }
        CameraUseList::Unread | CameraUseList::Read(_) => None,
    }
}

/// One recorded use: the program, then the camera and when it was used.
fn camera_use_item(index: usize, camera_use: &CameraUse) -> SettingItem {
    let program = camera_use
        .program
        .clone()
        .map_or_else(|| tr!("privacy.camera_use_unknown"), SharedString::from);
    SettingItem::new(
        program,
        SettingField::render(move |_, _, _| {
            gpui::div().debug_selector(move || format!("privacy-camera-use-{index}"))
        }),
    )
    .description(camera_use_description(camera_use, &Local))
}

/// The camera and the time of a use, in the time zone `zone`.
fn camera_use_description<Z: TimeZone>(camera_use: &CameraUse, zone: &Z) -> SharedString
where
    Z::Offset: std::fmt::Display,
{
    let camera = &camera_use.camera;
    let start = date_text(camera_use.started, zone);
    match camera_use.ended {
        CameraUseEnd::InUse => tr!("privacy.camera_use_now", camera = camera, start = start),
        CameraUseEnd::At(end) => tr!(
            "privacy.camera_use_ended",
            camera = camera,
            start = start,
            end = date_text(end, zone)
        ),
        CameraUseEnd::Unknown => {
            tr!("privacy.camera_use_no_end", camera = camera, start = start)
        }
    }
}

/// Unix seconds as a date and time in the language's order. A number too large to be
/// a date shows as it is.
fn date_text<Z: TimeZone>(seconds: u64, zone: &Z) -> String
where
    Z::Offset: std::fmt::Display,
{
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || seconds.to_string(),
            |date| {
                date.with_timezone(zone)
                    .format(&tr!("privacy.camera_use_date_format"))
                    .to_string()
            },
        )
}

/// The "When the camera is off" group: the virtual camera switch, and below it,
/// only while the switch is on, the physical camera, what to show, and the image
/// settings when an image is shown.
fn virtual_camera_group(view: &PrivacyView) -> SettingGroup {
    let settings = &view.privacy.virtual_camera;
    let mut group = SettingGroup::new()
        .title(tr!("privacy.when_camera_off"))
        .item(virtual_camera_switch_item(view.source));
    if !settings.enabled {
        return group;
    }
    group = group
        .item(use_camera_item(connected_cameras(&view.cameras)))
        .item(choice_item(tr!("privacy.show"), show_field()));
    if settings.placeholder == CameraPlaceholder::LastFrame {
        group = group.item(choice_item(tr!("privacy.no_last_image"), fallback_field()));
    }
    if shows_image(settings) {
        let preview = match view.image_file {
            Some(ImageFile::Present) => settings.image.clone(),
            Some(ImageFile::Missing) | None => None,
        };
        group = group
            .item(image_item(settings.image.as_deref(), view.image_file))
            .item(choice_item(tr!("privacy.image_fit"), fit_field()))
            .item(preview_item(preview, settings.fit));
    }
    group
}

/// Whether the virtual camera shows the chosen image: when the placeholder is the
/// image, or when the last frame is shown and the fallback is the image.
#[must_use]
fn shows_image(settings: &VirtualCameraSettings) -> bool {
    match settings.placeholder {
        CameraPlaceholder::Image => true,
        CameraPlaceholder::LastFrame => settings.fallback == PlaceholderFallback::Image,
        CameraPlaceholder::Black => false,
    }
}

/// The description under the virtual camera switch. Without the source installed
/// the switch cannot be turned on: Windows 10 or older has no virtual cameras, and
/// on Windows 11 the user has to allow it first.
#[must_use]
fn virtual_camera_description(source: CameraSourceState) -> SharedString {
    match source {
        CameraSourceState::Unsupported => tr!("privacy.virtual_camera_needs_windows_11"),
        CameraSourceState::NotInstalled => tr!("privacy.virtual_camera_needs_permission"),
        CameraSourceState::Installed => tr!("privacy.virtual_camera_description"),
    }
}

/// The virtual camera switch. It is disabled only while the camera source is
/// not installed and the setting is off, so a switch that is on can always be turned off.
/// Beside it is the button that allows the virtual camera, or removes it while it is off.
fn virtual_camera_switch_item(source: CameraSourceState) -> SettingItem {
    let installed = source == CameraSourceState::Installed;
    SettingItem::new(
        tr!("privacy.virtual_camera"),
        SettingField::render(move |_, _, cx| {
            let enabled = AppState::try_read(cx)
                .is_some_and(|state| state.app_settings().privacy.virtual_camera.enabled);
            let button = match source {
                CameraSourceState::NotInstalled => Some(virtual_camera_button(
                    "privacy-virtual-camera-allow",
                    tr!("privacy.allow"),
                    CameraPermissionRequest::AllowVirtualCamera,
                )),
                CameraSourceState::Installed if !enabled => Some(virtual_camera_button(
                    "privacy-virtual-camera-remove",
                    tr!("privacy.remove"),
                    CameraPermissionRequest::RemoveVirtualCamera,
                )),
                CameraSourceState::Installed | CameraSourceState::Unsupported => None,
            };
            gpui::div()
                .flex()
                .items_center()
                .gap_2()
                .children(button)
                .child(
                    gpui::div()
                        .debug_selector(|| "privacy-virtual-camera-switch".into())
                        .child(
                            Switch::new("privacy-virtual-camera-switch")
                                .accessibility_label(tr!("privacy.virtual_camera"))
                                .checked(enabled)
                                .disabled(!installed && !enabled)
                                .on_click(move |checked: &bool, _, cx| {
                                    AppState::apply(cx, |state| {
                                        state.commit_virtual_camera_enabled(*checked)
                                    });
                                }),
                        ),
                )
        }),
    )
    .description(virtual_camera_description(source))
}

/// The button that asks Windows to allow or remove the virtual camera. `selector`
/// is the test hook on it.
fn virtual_camera_button(
    selector: &'static str,
    label: SharedString,
    request: CameraPermissionRequest,
) -> gpui::Div {
    gpui::div().debug_selector(move || selector.into()).child(
        control_button(selector)
            .label(label)
            .on_click(move |_, _, cx| {
                AppState::request_camera_permission(cx, request.clone());
            }),
    )
}

/// The connected cameras, the ones the virtual camera can show.
fn connected_cameras(cameras: &[CameraRow]) -> Vec<CameraRow> {
    cameras
        .iter()
        .filter(|row| row.status == CameraStatus::Connected)
        .cloned()
        .collect()
}

/// The connected camera the virtual camera shows: the saved choice when it is
/// connected, otherwise the first connected camera.
fn selected_camera<'a>(
    saved: Option<&ChosenCamera>,
    connected: &'a [CameraRow],
) -> Option<&'a CameraRow> {
    saved
        .and_then(|choice| connected.iter().find(|row| row.id == choice.id))
        .or_else(|| connected.first())
}

/// The physical camera the virtual camera shows. With no connected camera it
/// explains why and offers no choice.
fn use_camera_item(connected: Vec<CameraRow>) -> SettingItem {
    if connected.is_empty() {
        return SettingItem::new(
            tr!("privacy.use_camera"),
            SettingField::render(|_, _, _| gpui::div()),
        )
        .description(tr!("privacy.no_cameras"));
    }
    SettingItem::new(
        tr!("privacy.use_camera"),
        SettingField::render(move |_, _, cx| {
            let saved = AppState::try_read(cx)
                .and_then(|state| state.app_settings().privacy.virtual_camera.source.clone());
            let selected = selected_camera(saved.as_ref(), &connected);
            let label = selected.map_or_else(
                || tr!("privacy.no_cameras"),
                |row| SharedString::from(row.name.clone()),
            );
            let selected_id = selected.map(|row| row.id.clone());
            gpui::div()
                .debug_selector(|| "privacy-virtual-camera-source".into())
                .child(
                    control_button("privacy-virtual-camera-source-button")
                        .label(label)
                        .dropdown_menu_with_anchor(
                            Anchor::TopRight,
                            camera_source_menu(connected.clone(), selected_id),
                        ),
                )
        }),
    )
}

/// The menu of connected cameras, the one the virtual camera shows checked.
fn camera_source_menu(
    connected: Vec<CameraRow>,
    selected: Option<String>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        connected.iter().fold(menu, |menu, row| {
            let choice = ChosenCamera {
                id: row.id.clone(),
                name: row.name.clone(),
            };
            let checked = selected.as_deref() == Some(row.id.as_str());
            menu.item(
                PopupMenuItem::new(SharedString::from(row.name.clone()))
                    .checked(checked)
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| {
                            state.commit_virtual_camera_source(Some(choice.clone()))
                        });
                    }),
            )
        })
    }
}

/// A dropdown over a fixed set of choices in the virtual camera settings.
#[derive(Clone, Copy)]
struct ChoiceField<T: 'static> {
    /// The test hook on the dropdown's container.
    selector: &'static str,
    /// Every choice, in menu order.
    options: &'static [T],
    /// Reads the current choice from the virtual camera settings.
    read: fn(&VirtualCameraSettings) -> T,
    /// The name of a choice, as the dropdown and its menu show it.
    label: fn(T) -> SharedString,
    /// Stores the choice picked from the menu.
    commit: fn(&mut AppState, T) -> StateEvents,
}

/// The "Show" choice: the last frame, the chosen image, or black.
fn show_field() -> ChoiceField<CameraPlaceholder> {
    ChoiceField {
        selector: "privacy-virtual-camera-show",
        options: &[
            CameraPlaceholder::LastFrame,
            CameraPlaceholder::Image,
            CameraPlaceholder::Black,
        ],
        read: |settings| settings.placeholder,
        label: show_label,
        commit: AppState::commit_camera_placeholder,
    }
}

/// The name of a "Show" choice.
fn show_label(placeholder: CameraPlaceholder) -> SharedString {
    match placeholder {
        CameraPlaceholder::LastFrame => tr!("privacy.show_last_image"),
        CameraPlaceholder::Image => tr!("privacy.show_chosen_image"),
        CameraPlaceholder::Black => tr!("privacy.show_black"),
    }
}

/// The choice for when there is no last image: black or the chosen image.
fn fallback_field() -> ChoiceField<PlaceholderFallback> {
    ChoiceField {
        selector: "privacy-virtual-camera-fallback",
        options: &[PlaceholderFallback::Black, PlaceholderFallback::Image],
        read: |settings| settings.fallback,
        label: fallback_label,
        commit: AppState::commit_placeholder_fallback,
    }
}

/// The name of a fallback choice.
fn fallback_label(fallback: PlaceholderFallback) -> SharedString {
    match fallback {
        PlaceholderFallback::Black => tr!("privacy.show_black"),
        PlaceholderFallback::Image => tr!("privacy.show_chosen_image"),
    }
}

/// The choice for how the image fills the frame: fill it, or fit the whole image.
fn fit_field() -> ChoiceField<ImageFit> {
    ChoiceField {
        selector: "privacy-image-fit",
        options: &[ImageFit::Fill, ImageFit::Whole],
        read: |settings| settings.fit,
        label: fit_label,
        commit: AppState::commit_image_fit,
    }
}

/// The name of a fit choice.
fn fit_label(fit: ImageFit) -> SharedString {
    match fit {
        ImageFit::Fill => tr!("privacy.fit_fill"),
        ImageFit::Whole => tr!("privacy.fit_whole"),
    }
}

/// A row with a dropdown over `field`'s choices. The current choice is read from
/// the state when the row is drawn.
fn choice_item<T>(title: SharedString, field: ChoiceField<T>) -> SettingItem
where
    T: Copy + Default + PartialEq + 'static,
{
    SettingItem::new(
        title,
        SettingField::render(move |_, _, cx| {
            let current = AppState::try_read(cx).map_or_else(T::default, |state| {
                (field.read)(&state.app_settings().privacy.virtual_camera)
            });
            gpui::div()
                .debug_selector(move || field.selector.into())
                .child(
                    control_button(format!("{}-button", field.selector))
                        .label((field.label)(current))
                        .dropdown_menu_with_anchor(Anchor::TopRight, choice_menu(field, current)),
                )
        }),
    )
}

/// The menu of a dropdown over `field`'s choices, the current one checked.
fn choice_menu<T>(
    field: ChoiceField<T>,
    current: T,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static
where
    T: Copy + PartialEq + 'static,
{
    move |menu, _window, _cx| {
        field.options.iter().copied().fold(menu, |menu, option| {
            menu.item(
                PopupMenuItem::new((field.label)(option))
                    .checked(current == option)
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| (field.commit)(state, option));
                    }),
            )
        })
    }
}

/// The chosen image's row. Its title is the file name, or that no image is
/// chosen. The button opens the file picker. A chosen file that is missing gets a
/// warning under the button.
fn image_item(image: Option<&Path>, file: Option<ImageFile>) -> SettingItem {
    let title = image
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map_or_else(
            || tr!("privacy.no_image_chosen"),
            |name| SharedString::from(name.to_owned()),
        );
    let missing = file == Some(ImageFile::Missing);
    SettingItem::new(
        title,
        SettingField::render(move |_, _, cx| {
            let mut field = gpui::div().flex().flex_col().gap_1().items_end().child(
                gpui::div()
                    .debug_selector(|| "privacy-image-choose".into())
                    .child(
                        control_button("privacy-image-choose-button")
                            .label(tr!("privacy.choose_image"))
                            .on_click(move |_, _, cx| choose_image(cx)),
                    ),
            );
            if missing {
                field = field.child(
                    gpui::div()
                        .debug_selector(|| "privacy-image-missing".into())
                        .text_color(crate::ui::theme::palette(cx).text_warning)
                        .child(tr!("privacy.image_missing")),
                );
            }
            field
        }),
    )
}

/// Open the file picker for one file and store it as the placeholder image. The
/// picker has no extension filter, so a file that is not a PNG or JPEG is ignored.
fn choose_image(cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: None,
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = picked.await else {
            return;
        };
        let Some(path) = paths
            .into_iter()
            .next()
            .filter(|path| is_supported_image(path))
        else {
            return;
        };
        cx.update(|cx| {
            AppState::apply(cx, |state| state.commit_placeholder_image(Some(path)));
        });
    })
    .detach();
}

/// Whether a file has an extension the placeholder accepts. The check ignores
/// case, so `PHOTO.JPG` passes.
fn is_supported_image(path: &Path) -> bool {
    const IMAGE_EXTENSIONS: [&str; 3] = ["png", "jpg", "jpeg"];
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        })
}

/// How the image fills the preview: `Fill` crops it to the frame, `Whole` shows
/// all of it.
fn object_fit(fit: ImageFit) -> ObjectFit {
    match fit {
        ImageFit::Fill => ObjectFit::Cover,
        ImageFit::Whole => ObjectFit::Contain,
    }
}

/// The preview of the placeholder image, 16:9 on black, with its caption. `image`
/// is the file to show, and `None` when there is no file that can be shown.
fn preview_item(image: Option<PathBuf>, fit: ImageFit) -> SettingItem {
    SettingItem::new(
        tr!("privacy.preview_caption"),
        SettingField::render(move |_, _, _| {
            let mut frame = gpui::div()
                .debug_selector(|| "privacy-image-preview".into())
                .w(gpui::px(240.))
                .h(gpui::px(135.))
                .bg(gpui::black());
            if let Some(path) = image.clone() {
                frame = frame.child(gpui::img(path).size_full().object_fit(object_fit(fit)));
            }
            frame
        }),
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px, size};
    use openlogi_core::config::{
        CameraPlaceholder, CameraTargets, ChosenMicrophone, Config, MicrophoneTargets,
        PlaceholderFallback, PrivacySettings,
    };
    use openlogi_hook::{
        CameraConnection, CameraPermission, CameraPower, CameraSourceState, ElevatedRun,
        Microphone, MicrophoneConnection, MuteState, SystemCamera, camera_key,
    };
    use openlogi_ipc::{CameraUse, CameraUseEnd, CameraUseReport, CameraWatch};

    use super::super::{SettingsPage, SettingsView};
    use super::{
        camera_use_description, camera_use_list_note, is_supported_image, shows_image,
        virtual_camera_description,
    };
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::system_cameras::FakeRunner;
    use crate::state::{AppState, CameraUseList, CameraUsesView, Sources};

    /// A camera read that finds nothing, so no test reads the real devices.
    fn no_cameras() -> (Vec<SystemCamera>, CameraPermission) {
        (Vec::new(), CameraPermission::default())
    }

    /// A camera source read that finds nothing.
    fn no_camera_source() -> CameraSourceState {
        CameraSourceState::NotInstalled
    }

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

    fn camera_use(program: Option<&str>, ended: CameraUseEnd) -> CameraUse {
        CameraUse {
            program: program.map(str::to_owned),
            camera: "Webcam".to_owned(),
            started: 1_766_400_000,
            ended,
        }
    }

    fn report(uses: Vec<CameraUse>) -> CameraUseReport {
        CameraUseReport {
            watch: CameraWatch::Watching,
            uses,
        }
    }

    /// The heading row tells an empty list from one that is not watched yet, and from one
    /// that could not be read, watched or cleared.
    #[test]
    fn the_camera_use_heading_says_what_went_wrong() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let note = |list, clear_failed| {
            camera_use_list_note(&CameraUsesView { list, clear_failed })
                .map(|note| note.to_string())
        };
        let used = report(vec![camera_use(None, CameraUseEnd::InUse)]);
        let unwatched = CameraUseReport {
            watch: CameraWatch::Unavailable,
            ..used.clone()
        };
        let starting = CameraUseReport {
            watch: CameraWatch::Starting,
            uses: Vec::new(),
        };
        assert_eq!(note(CameraUseList::Unread, false), None);
        assert_eq!(note(CameraUseList::Read(used.clone()), false), None);
        for (list, clear_failed, expected) in [
            (
                CameraUseList::Read(report(Vec::new())),
                false,
                "No use recorded yet",
            ),
            (
                CameraUseList::Read(starting),
                false,
                "Starting to watch the cameras…",
            ),
            (
                CameraUseList::Unavailable,
                true,
                "The list cannot be read right now",
            ),
            (
                CameraUseList::Read(unwatched),
                false,
                "Windows is not reporting camera use, so new uses are not listed",
            ),
            (
                CameraUseList::Read(used),
                true,
                "The list could not be cleared. Try again.",
            ),
        ] {
            assert_eq!(note(list, clear_failed).as_deref(), Some(expected));
        }
    }

    /// Each recorded use gets a row, the switch turns the setting on, and clearing
    /// asks the agent instead of emptying the list by itself.
    #[gpui::test]
    fn the_camera_uses_are_listed_and_cleared_through_the_agent(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let mut visual = open_privacy(
            cx,
            Vec::new(),
            CameraPermission::default(),
            CameraTargets::default(),
        );
        assert!(visual.debug_bounds("privacy-camera-use-0").is_none());
        let uses = vec![
            camera_use(Some("Zoom"), CameraUseEnd::InUse),
            camera_use(None, CameraUseEnd::At(1_766_400_060)),
        ];
        visual.update(|window, cx| {
            AppState::apply(cx, |state| {
                state.set_camera_uses(Some(report(uses.clone())))
            });
            window.draw(cx).clear(cx);
        });
        assert!(visual.debug_bounds("privacy-camera-use-0").is_some());
        assert!(visual.debug_bounds("privacy-camera-use-1").is_some());

        for selector in ["privacy-camera-use-switch", "privacy-camera-use-clear"] {
            let bounds = visual.debug_bounds(selector).expect("the control is drawn");
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.update(|_, cx| {
            let state = AppState::try_read(cx).expect("the state is installed");
            assert!(state.app_settings().privacy.camera_use);
            assert_eq!(state.camera_uses().uses(), uses);
        });
    }

    /// Every language's sentence and date pattern works, for each way a use can end.
    #[test]
    fn a_camera_use_says_the_camera_and_the_time_in_every_language() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        for locale in rust_i18n::available_locales!() {
            rust_i18n::set_locale(&locale);
            for ended in [
                CameraUseEnd::InUse,
                CameraUseEnd::At(1_766_400_060),
                CameraUseEnd::Unknown,
            ] {
                let text = camera_use_description(&camera_use(None, ended), &chrono::Utc);
                assert!(text.contains("Webcam"), "{locale}: {text}");
                assert!(text.contains("2025"), "{locale}: {text}");
                assert!(!text.contains('%'), "{locale}: {text}");
            }
        }
        rust_i18n::set_locale("en");
        assert_eq!(
            camera_use_description(
                &camera_use(None, CameraUseEnd::At(1_766_400_060)),
                &chrono::Utc
            ),
            "Webcam, 2025-12-22 10:40 to 2025-12-22 10:41"
        );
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

    /// Opens Settings on the Privacy page in a window 1600 pixels tall, with one
    /// connected camera, the camera source state, and the virtual camera choices
    /// injected. The image, when given, is checked on disk as it is chosen.
    fn open_virtual_camera(
        cx: &mut TestAppContext,
        source: CameraSourceState,
        enabled: bool,
        placeholder: CameraPlaceholder,
        fallback: PlaceholderFallback,
        image: Option<PathBuf>,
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
            AppState::apply(cx, |state| {
                state.set_system_cameras(
                    vec![camera("a", "Webcam", true)],
                    CameraPermission::default(),
                )
            });
            AppState::apply(cx, |state| state.set_virtual_camera_status(source, None));
            AppState::apply(cx, |state| state.commit_virtual_camera_enabled(enabled));
            AppState::apply(cx, |state| state.commit_camera_placeholder(placeholder));
            AppState::apply(cx, |state| state.commit_placeholder_fallback(fallback));
            if let Some(image) = image {
                AppState::apply(cx, |state| state.commit_placeholder_image(Some(image)));
            }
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

    /// A click on the virtual camera switch turns the virtual camera on only when
    /// the camera source is installed. Without it the switch is disabled and stays
    /// off.
    #[gpui::test]
    fn the_virtual_camera_switch_turns_on_only_when_the_source_is_installed(
        cx: &mut TestAppContext,
    ) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        for (source, turns_on) in [
            (CameraSourceState::Unsupported, false),
            (CameraSourceState::NotInstalled, false),
            (CameraSourceState::Installed, true),
        ] {
            let mut visual = open_virtual_camera(
                cx,
                source,
                false,
                CameraPlaceholder::Black,
                PlaceholderFallback::Black,
                None,
            );
            let bounds = visual
                .debug_bounds("privacy-virtual-camera-switch")
                .expect("the virtual camera switch is drawn");
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));

            let enabled = visual.update(|_, cx| {
                AppState::try_read(cx)
                    .is_some_and(|state| state.app_settings().privacy.virtual_camera.enabled)
            });
            assert_eq!(enabled, turns_on, "{source:?}");
        }
    }

    /// The virtual camera has its own consent: its button asks for the camera
    /// source alone, and removing it is offered only while the camera is off.
    #[gpui::test]
    fn the_virtual_camera_is_allowed_and_removed_on_its_own(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        for (source, enabled, button) in [
            (CameraSourceState::Unsupported, false, None),
            (
                CameraSourceState::NotInstalled,
                false,
                Some(("privacy-virtual-camera-allow", "allow-virtual-camera")),
            ),
            (
                CameraSourceState::Installed,
                false,
                Some(("privacy-virtual-camera-remove", "remove-virtual-camera")),
            ),
            (CameraSourceState::Installed, true, None),
        ] {
            let mut visual = open_virtual_camera(
                cx,
                source,
                enabled,
                CameraPlaceholder::Black,
                PlaceholderFallback::Black,
                None,
            );
            let fake = FakeRunner::answering(Ok(ElevatedRun::Declined));
            let runner = Arc::clone(&fake);
            visual.update(|_, cx| {
                AppState::update(cx, |state, _| {
                    state.set_camera_runner(runner);
                    state.set_camera_reader(no_cameras);
                    state.set_camera_source_reader(no_camera_source);
                });
            });

            let mut expected = Vec::new();
            for selector in [
                "privacy-virtual-camera-allow",
                "privacy-virtual-camera-remove",
            ] {
                let bounds = visual.debug_bounds(selector);
                let verb = button.and_then(|(shown, verb)| (shown == selector).then_some(verb));
                assert_eq!(bounds.is_some(), verb.is_some(), "{source:?} {selector}");
                if let (Some(bounds), Some(verb)) = (bounds, verb) {
                    visual.simulate_click(bounds.center(), Modifiers::default());
                    visual.run_until_parked();
                    expected.push(vec!["camera-permission".to_owned(), verb.to_owned()]);
                }
            }
            assert_eq!(*fake.calls.lock().unwrap(), expected, "{source:?}");
        }
    }

    /// A virtual camera that is already on can be turned off even when its source
    /// is no longer installed.
    #[gpui::test]
    fn a_switch_that_is_on_can_be_turned_off_without_the_source(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        for source in [
            CameraSourceState::Unsupported,
            CameraSourceState::NotInstalled,
        ] {
            let mut visual = open_virtual_camera(
                cx,
                source,
                true,
                CameraPlaceholder::Black,
                PlaceholderFallback::Black,
                None,
            );
            let bounds = visual
                .debug_bounds("privacy-virtual-camera-switch")
                .expect("the virtual camera switch is drawn");
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));

            let enabled = visual.update(|_, cx| {
                AppState::try_read(cx)
                    .is_some_and(|state| state.app_settings().privacy.virtual_camera.enabled)
            });
            assert!(!enabled, "{source:?}");
        }
    }

    /// With the virtual camera off, only its switch is drawn. Turned on, the rows
    /// below it follow the "Show" choice: the fallback row only for the last frame,
    /// the image rows only when an image is shown.
    #[gpui::test]
    fn the_rows_below_the_switch_follow_the_show_choice(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let mut visual = open_virtual_camera(
            cx,
            CameraSourceState::Installed,
            false,
            CameraPlaceholder::LastFrame,
            PlaceholderFallback::Image,
            None,
        );
        assert!(
            visual
                .debug_bounds("privacy-virtual-camera-switch")
                .is_some()
        );
        assert!(visual.debug_bounds("privacy-virtual-camera-show").is_none());
        assert!(
            visual
                .debug_bounds("privacy-virtual-camera-source")
                .is_none()
        );

        let cases = [
            (
                CameraPlaceholder::Black,
                PlaceholderFallback::Black,
                false,
                false,
            ),
            (
                CameraPlaceholder::LastFrame,
                PlaceholderFallback::Black,
                true,
                false,
            ),
            (
                CameraPlaceholder::LastFrame,
                PlaceholderFallback::Image,
                true,
                true,
            ),
            (
                CameraPlaceholder::Image,
                PlaceholderFallback::Black,
                false,
                true,
            ),
        ];
        for (placeholder, fallback, fallback_row, image_rows) in cases {
            visual = open_virtual_camera(
                cx,
                CameraSourceState::Installed,
                true,
                placeholder,
                fallback,
                None,
            );
            let case = format!("{placeholder:?} / {fallback:?}");
            assert!(
                visual
                    .debug_bounds("privacy-virtual-camera-source")
                    .is_some(),
                "{case}"
            );
            assert!(
                visual.debug_bounds("privacy-virtual-camera-show").is_some(),
                "{case}"
            );
            assert_eq!(
                visual
                    .debug_bounds("privacy-virtual-camera-fallback")
                    .is_some(),
                fallback_row,
                "{case}"
            );
            assert_eq!(
                visual.debug_bounds("privacy-image-choose").is_some(),
                image_rows,
                "{case}"
            );
            assert_eq!(
                visual.debug_bounds("privacy-image-fit").is_some(),
                image_rows,
                "{case}"
            );
            assert_eq!(
                visual.debug_bounds("privacy-image-preview").is_some(),
                image_rows,
                "{case}"
            );
        }
    }

    /// A chosen image that is not on disk gets the warning. One that is gets none.
    #[gpui::test]
    fn a_missing_placeholder_image_is_flagged_and_a_present_one_is_not(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let missing = PathBuf::from("openlogi-no-such-placeholder-image.png");
        let mut visual = open_virtual_camera(
            cx,
            CameraSourceState::Installed,
            true,
            CameraPlaceholder::Image,
            PlaceholderFallback::Black,
            Some(missing),
        );
        assert!(visual.debug_bounds("privacy-image-missing").is_some());

        let present = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        visual = open_virtual_camera(
            cx,
            CameraSourceState::Installed,
            true,
            CameraPlaceholder::Image,
            PlaceholderFallback::Black,
            Some(present),
        );
        assert!(visual.debug_bounds("privacy-image-missing").is_none());
    }

    /// The description under the switch says why it is off: Windows 10 or older
    /// cannot have the camera source at all.
    #[test]
    fn the_virtual_camera_description_says_why_the_switch_is_off() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        assert_eq!(
            virtual_camera_description(CameraSourceState::Unsupported),
            tr!("privacy.virtual_camera_needs_windows_11")
        );
        assert_eq!(
            virtual_camera_description(CameraSourceState::NotInstalled),
            tr!("privacy.virtual_camera_needs_permission")
        );
        assert_eq!(
            virtual_camera_description(CameraSourceState::Installed),
            tr!("privacy.virtual_camera_description")
        );
    }

    /// Only PNG and JPEG files pass, whatever the case of the extension.
    #[test]
    fn only_png_and_jpeg_files_are_accepted_whatever_the_extension_case() {
        assert!(is_supported_image(Path::new("photo.png")));
        assert!(is_supported_image(Path::new("PHOTO.PNG")));
        assert!(is_supported_image(Path::new("shot.JPG")));
        assert!(is_supported_image(Path::new("shot.jpeg")));
        assert!(!is_supported_image(Path::new("clip.gif")));
        assert!(!is_supported_image(Path::new("image.png.exe")));
        assert!(!is_supported_image(Path::new("no_extension")));
    }

    /// The image rows belong to the image placeholder, and to the last frame with
    /// the image as its fallback.
    #[test]
    fn the_image_rows_show_for_the_image_placeholder_and_the_image_fallback_only() {
        let mut settings = PrivacySettings::default().virtual_camera;
        settings.placeholder = CameraPlaceholder::Image;
        assert!(shows_image(&settings));
        settings.placeholder = CameraPlaceholder::Black;
        assert!(!shows_image(&settings));
        settings.placeholder = CameraPlaceholder::LastFrame;
        settings.fallback = PlaceholderFallback::Black;
        assert!(!shows_image(&settings));
        settings.fallback = PlaceholderFallback::Image;
        assert!(shows_image(&settings));
    }
}
