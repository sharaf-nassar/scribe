//! GPUI paint surface for the remote-connect picker.

use gpui::{AnyElement, App, MouseButton, Rgba, Role, ScrollHandle, div, prelude::*, px, relative};
use scribe_common::theme::ChromeColors;

use crate::{remote::PickerView, tab_bar::srgba};

/// Theme-derived colours for the remote-connect picker.
#[derive(Clone, Copy)]
pub struct RemotePickerColors {
    backdrop: Rgba,
    panel: Rgba,
    border: Rgba,
    title: Rgba,
    text: Rgba,
    dim: Rgba,
    selected: Rgba,
    accent: Rgba,
}

impl From<&ChromeColors> for RemotePickerColors {
    fn from(chrome: &ChromeColors) -> Self {
        Self {
            backdrop: Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.62 },
            panel: Rgba { a: 1.0, ..srgba(chrome.tab_bar_active_bg) },
            border: Rgba { a: 0.45, ..srgba(chrome.accent) },
            title: srgba(chrome.tab_text_active),
            text: Rgba { a: 0.85, ..srgba(chrome.tab_text_active) },
            dim: Rgba { a: 0.70, ..srgba(chrome.tab_text_active) },
            selected: Rgba { a: 0.19, ..srgba(chrome.accent) },
            accent: srgba(chrome.accent),
        }
    }
}

fn picker_list(
    view: &PickerView,
    colors: &RemotePickerColors,
    scroll: &ScrollHandle,
    activate: impl Fn(Option<usize>, &mut App) + Clone + 'static,
) -> AnyElement {
    let hover = Rgba { a: 0.10, ..colors.accent };
    let rows = view.rows.iter().enumerate().map(|(index, row)| {
        let selected = view.selected == Some(index);
        let activate = activate.clone();
        div()
            .id(("remote-row", index))
            .flex_none()
            .px_3()
            .py_2()
            .border_l_2()
            .border_color(if selected { colors.accent } else { Rgba::default() })
            .bg(if selected { colors.selected } else { Rgba::default() })
            .text_sm()
            .text_color(if row.dim {
                colors.dim
            } else if selected {
                colors.title
            } else {
                colors.text
            })
            .when(view.selectable && !row.dim, |el| {
                el.role(Role::Button)
                    .aria_label(row.text.clone())
                    .aria_selected(selected)
                    .cursor_pointer()
                    .when(!selected, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(move |_, _, cx| activate(Some(index), cx))
            })
            .child(row.text.clone())
    });
    div()
        .id("remote-rows")
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .gap_1()
        .children(rows)
        .into_any_element()
}

/// The picker dismisses on a backdrop click. Recovery can appear under a
/// click meant for a terminal, so only its explicit controls dismiss it.
#[must_use]
pub fn remote_picker_overlay(
    view: &PickerView,
    colors: &RemotePickerColors,
    scroll: &ScrollHandle,
    dismiss_on_backdrop: bool,
    activate: impl Fn(Option<usize>, &mut App) + Clone + 'static,
) -> AnyElement {
    let hover = Rgba { a: 0.10, ..colors.accent };
    let rows = picker_list(view, colors, scroll, activate.clone());
    let back = activate.clone();
    div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.backdrop)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            if dismiss_on_backdrop {
                back(None, cx);
            }
        })
        .child(
            div()
                .id("remote-picker")
                .role(Role::Dialog)
                .aria_label(view.title.clone())
                .w(px(580.0))
                .max_w(relative(0.94))
                .max_h(relative(0.86))
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .bg(colors.panel)
                .border_1()
                .border_color(colors.border)
                .rounded(px(4.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_none()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_lg()
                                .text_color(colors.title)
                                .child(view.title.clone()),
                        )
                        .child(
                            div()
                                .id("remote-back")
                                .role(Role::Button)
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .text_sm()
                                .text_color(colors.title)
                                .hover(move |s| s.bg(hover))
                                .child(view.escape_label)
                                .on_click(move |_, _, cx| activate(None, cx)),
                        ),
                )
                .children(
                    view.subtitle
                        .as_ref()
                        .map(|text| div().text_sm().text_color(colors.text).child(text.clone())),
                )
                .child(rows)
                .children(view.footer.as_ref().map(|text| {
                    div().mt_2().flex_none().text_sm().text_color(colors.text).child(text.clone())
                })),
        )
        .into_any_element()
}
