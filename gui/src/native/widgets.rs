use crate::icons::glyph;
use crate::prefs::GuiPrefs;
use gpui::prelude::FluentBuilder;
use gpui::{
    div, px, rgb, Div, ElementId, InteractiveElement, ParentElement, Rgba, SharedString, Stateful,
    StatefulInteractiveElement, Styled,
};
#[cfg(not(windows))]
use gpui::{App, ClickEvent, Window};
use gpui_component::StyledExt;

pub(super) const CAPTION_HEIGHT: f32 = 32.;
pub(super) const CAPTION_BUTTON_WIDTH: f32 = 40.;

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
    pub success: Rgba,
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
            success: rgb(0x8bb69a),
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
            success: rgb(0x427757),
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
    let label = label.into();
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
        .when(!label.is_empty(), |el| el.child(label))
}

pub(super) fn caption_button(
    id: &'static str,
    icon: &'static str,
    p: Palette,
    #[cfg(not(windows))] on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let button = div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .h_full()
        .w(px(CAPTION_BUTTON_WIDTH))
        .cursor_pointer()
        .hover(move |s| s.bg(p.tint));
    #[cfg(not(windows))]
    let button = button.on_click(on_click);
    button.child(glyph(icon, p.text))
}

pub(super) fn heading(title: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .text_xl()
        .font_semibold()
        .text_color(p.text)
        .child(title.into())
}
