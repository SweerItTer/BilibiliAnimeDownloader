use crate::prefs::GuiPrefs;
use gpui::prelude::FluentBuilder;
use gpui::{
    div, px, rgb, App, ClickEvent, Div, ElementId, InteractiveElement, ParentElement, Rgba,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, WindowControlArea,
};
use gpui_component::StyledExt;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub canvas: Rgba,
    pub rail: Rgba,
    pub surface: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    pub tint: Rgba,
    pub on_accent: Rgba,
    pub danger: Rgba,
}

pub(super) fn palette(prefs: &GuiPrefs, dark: bool) -> Palette {
    let (light, dark_accent, light_tint, dark_tint, dark_ink) = match prefs.theme.as_str() {
        "violet" => (0x5b489e, 0xbca8ed, 0xede9f7, 0x392c50, 0x211733),
        "2233-pink" => (0xa63a60, 0xe697b3, 0xf8e9ee, 0x432c36, 0x29171f),
        "matcha" => (0x206f4b, 0x74c497, 0xe6f3eb, 0x253c31, 0x142a1e),
        "sunset" => (0x974b20, 0xe4ad7c, 0xf7eee6, 0x453528, 0x302116),
        _ => (0x146c86, 0x82bdd0, 0xe7f2f5, 0x253740, 0x12262d),
    };
    if dark {
        Palette {
            canvas: rgb(0x202020),
            rail: rgb(0x181818),
            surface: rgb(0x282828),
            text: rgb(0xf2f2f2),
            muted: rgb(0xb7b7b7),
            border: rgb(0x868686),
            accent: rgb(dark_accent),
            tint: rgb(dark_tint),
            on_accent: rgb(dark_ink),
            danger: rgb(0xf1a8b5),
        }
    } else {
        Palette {
            canvas: rgb(0xffffff),
            rail: rgb(0xf5f5f5),
            surface: rgb(0xf7f7f7),
            text: rgb(0x202020),
            muted: rgb(0x5e5e5e),
            border: rgb(0x888888),
            accent: rgb(light),
            tint: rgb(light_tint),
            on_accent: rgb(0xffffff),
            danger: rgb(0x963d4f),
        }
    }
}

pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: Palette,
    primary: bool,
) -> Stateful<Div> {
    action_button(id, label, p, primary, true)
}

pub(super) fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: Palette,
    primary: bool,
    enabled: bool,
) -> Stateful<Div> {
    let (surface, text, border) = match (primary, enabled) {
        (_, false) => (p.surface, p.muted, p.surface),
        (true, true) => (p.accent, p.on_accent, p.accent),
        (false, true) => (p.surface, p.text, Rgba { a: 0.13, ..p.muted }),
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .min_h(px(36.))
        .px(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(surface)
        .text_color(text)
        .text_sm()
        .when(enabled, |el| {
            el.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(if primary { p.accent } else { p.tint })
                        .border_color(p.accent)
                })
                .focus(move |s| s.border_color(p.accent))
        })
        .child(label.into())
}

/// A window caption control.
///
/// It must stay unfocusable: a focusable div prevents the mouse-down default, which stops GPUI
/// from recording the non-client press that performs the control on Windows.
///
/// On Windows, `window_control_area` lets the platform act once Windows identifies the control.
/// GPUI 0.2.2 answers `WM_NCHITTEST` from the last dispatched mouse position rather than the
/// queried point, so a click that arrives without a prior mouse move at the button is reported
/// as client area. The click listener covers that path; it never doubles up, because a
/// non-client press is consumed by the platform and is not dispatched as a click.
pub(super) fn caption_button(
    id: &'static str,
    label: &'static str,
    area: WindowControlArea,
    p: Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .h_full()
        .w(px(40.))
        .text_sm()
        .text_color(p.text)
        .cursor_pointer()
        .hover(move |s| s.bg(p.tint))
        .when(cfg!(windows), |el| el.window_control_area(area))
        .on_click(on_click)
        .child(label)
}

pub(super) fn heading(title: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_xl()
        .font_semibold()
        .text_color(p.text)
        .child(title.into())
}
