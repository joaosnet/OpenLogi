//! The keyboard card's Windows layout-switch rows: the toggle, and while it is
//! on, the on-connect and on-disconnect choices. The card shows them only on
//! Windows. Every name comes from the cache in `AppState`, so nothing here
//! calls Win32 while rendering.

use gpui::{
    Anchor, AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, Styled, Window, div,
};
use gpui_kit::component::{
    Disableable as _, Selectable as _,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use openlogi_core::config::{DisconnectLayout, InputLayoutId, LayoutSwitch};
use openlogi_hook::InputLayout;

use crate::state::{AppState, InputLayoutCatalog};
use crate::ui::components::{Toggle, control_button, toggle_row};
use crate::ui::theme::{Palette, Typography as _};

/// The layout-switch rows of the keyboard card, or `None` when no device is
/// selected to read them from.
pub(super) fn layout_switch_rows(cx: &App, pal: Palette) -> Option<AnyElement> {
    let state = AppState::try_read(cx)?;
    let setting = state.current_layout_switch();
    let catalog = state.input_layouts();
    let has_key = state.current_device_is_persistent();
    let toggle = toggle_row(
        "layout-switch-row",
        pal,
        tr!("device.layout_switch"),
        tr!("device.layout_switch_description"),
        Toggle::new("layout-switch-toggle")
            .selected(setting.enabled)
            .disabled(!has_key)
            .on_change(|on, _window, cx| {
                AppState::apply(cx, |state| state.commit_layout_switch_enabled(*on));
            }),
    );
    let rows = v_flex().gap_4().child(toggle);
    let rows = if !setting.enabled {
        rows
    } else if catalog.installed().len() < 2 {
        rows.child(single_layout_row(pal))
    } else {
        rows.child(on_connect_row(&setting, catalog, has_key, pal))
            .child(on_disconnect_row(&setting, catalog, has_key, pal))
    };
    Some(rows.into_any_element())
}

/// Windows has fewer than two layouts, so there is nothing to switch between;
/// say so and offer the place to add one.
fn single_layout_row(pal: Palette) -> impl IntoElement {
    v_flex()
        .debug_selector(|| "layout-switch-single".into())
        .gap_2()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("device.layout_switch_single")),
        )
        .child(
            div()
                .debug_selector(|| "layout-switch-open-settings-control".into())
                .child(
                    control_button("layout-switch-open-settings")
                        .outline()
                        .label(tr!("device.layout_switch_open_settings"))
                        .on_click(|_, _, cx| cx.open_url("ms-settings:regionlanguage")),
                ),
        )
}

/// The "On connect" choice: the layout to switch to when the keyboard connects.
fn on_connect_row(
    setting: &LayoutSwitch,
    catalog: &InputLayoutCatalog,
    has_key: bool,
    pal: Palette,
) -> impl IntoElement {
    let (label, note) = setting.on_connect.map_or_else(
        || (tr!("device.layout_switch_choose"), None),
        |id| installed_or_missing(catalog, id),
    );
    let chosen = setting.on_connect;
    choice_row(
        "layout-switch-connect",
        pal,
        tr!("device.layout_switch_on_connect"),
        note,
        control_button("layout-switch-connect-button")
            .label(label)
            .disabled(!has_key)
            .dropdown_menu_with_anchor(Anchor::TopRight, connect_menu(catalog, chosen)),
    )
}

/// The "On disconnect" choice: the layout to return to when the keyboard leaves.
fn on_disconnect_row(
    setting: &LayoutSwitch,
    catalog: &InputLayoutCatalog,
    has_key: bool,
    pal: Palette,
) -> impl IntoElement {
    let (label, note) = match setting.on_disconnect {
        DisconnectLayout::SystemDefault => (windows_default_name(catalog), None),
        DisconnectLayout::Previous => (tr!("device.layout_switch_previous"), None),
        DisconnectLayout::Layout(id) => installed_or_missing(catalog, id),
    };
    choice_row(
        "layout-switch-disconnect",
        pal,
        tr!("device.layout_switch_on_disconnect"),
        note,
        control_button("layout-switch-disconnect-button")
            .label(label)
            .disabled(!has_key)
            .dropdown_menu_with_anchor(
                Anchor::TopRight,
                disconnect_menu(catalog, setting.on_disconnect),
            ),
    )
}

/// A stacked row whose caption is the missing-layout note. The caption is left
/// out entirely when there is no note, so no empty line is drawn.
fn choice_row(
    selector: &'static str,
    pal: Palette,
    title: SharedString,
    note: Option<SharedString>,
    control: impl IntoElement,
) -> impl IntoElement {
    v_flex()
        .debug_selector(move || selector.into())
        .items_start()
        .gap_2()
        .child(
            v_flex()
                .w_full()
                .child(div().text_body().text_color(pal.text_primary).child(title))
                .children(note.map(|note| {
                    div()
                        .debug_selector(|| "layout-switch-missing-note".into())
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(note)
                })),
        )
        .child(
            div()
                .debug_selector(move || format!("{selector}-control"))
                .child(control),
        )
}

/// The button text for a chosen layout, and the note under it when the layout
/// is no longer installed. A missing layout reads as "Choose layout…".
fn installed_or_missing(
    catalog: &InputLayoutCatalog,
    id: InputLayoutId,
) -> (SharedString, Option<SharedString>) {
    if catalog.is_installed(id) {
        return (SharedString::from(layout_name(catalog, id)), None);
    }
    let note = tr!(
        "device.layout_switch_missing",
        layout => layout_name(catalog, id)
    );
    (tr!("device.layout_switch_choose"), Some(note))
}

/// The name of `id`, or its hex id when no name was read for it.
fn layout_name(catalog: &InputLayoutCatalog, id: InputLayoutId) -> String {
    catalog
        .label(id)
        .map_or_else(|| id.to_string(), str::to_owned)
}

/// "Windows default (<name>)" when the default is known, else plain.
fn windows_default_name(catalog: &InputLayoutCatalog) -> SharedString {
    catalog.default_label().map_or_else(
        || tr!("device.layout_switch_windows_default"),
        |name| tr!("device.layout_switch_windows_default_named", layout => name.to_owned()),
    )
}

/// The on-connect menu: every installed layout, the chosen one checked.
fn connect_menu(
    catalog: &InputLayoutCatalog,
    chosen: Option<InputLayoutId>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let layouts = installed_items(catalog.installed());
    move |menu, _window, _cx| {
        layouts.iter().fold(menu, |menu, (id, label)| {
            let id = *id;
            menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(chosen == Some(id))
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| state.commit_layout_on_connect(Some(id)));
                    }),
            )
        })
    }
}

/// The on-disconnect menu: the Windows default, "What was in use before", a
/// separator, then every installed layout. The current choice is checked.
fn disconnect_menu(
    catalog: &InputLayoutCatalog,
    chosen: DisconnectLayout,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let default_name = windows_default_name(catalog);
    let layouts = installed_items(catalog.installed());
    move |menu, _window, _cx| {
        let menu = menu
            .item(
                PopupMenuItem::new(default_name.clone())
                    .checked(chosen == DisconnectLayout::SystemDefault)
                    .on_click(|_, _, cx| {
                        AppState::apply(cx, |state| {
                            state.commit_layout_on_disconnect(DisconnectLayout::SystemDefault)
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(tr!("device.layout_switch_previous"))
                    .checked(chosen == DisconnectLayout::Previous)
                    .on_click(|_, _, cx| {
                        AppState::apply(cx, |state| {
                            state.commit_layout_on_disconnect(DisconnectLayout::Previous)
                        });
                    }),
            )
            .item(PopupMenuItem::separator());
        layouts.iter().fold(menu, |menu, (id, label)| {
            let id = *id;
            menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(chosen == DisconnectLayout::Layout(id))
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| {
                            state.commit_layout_on_disconnect(DisconnectLayout::Layout(id))
                        });
                    }),
            )
        })
    }
}

/// The id and display name of each installed layout, in Windows' order.
fn installed_items(installed: &[InputLayout]) -> Vec<(InputLayoutId, SharedString)> {
    installed
        .iter()
        .map(|layout| (layout.id, SharedString::from(layout.label.clone())))
        .collect()
}
