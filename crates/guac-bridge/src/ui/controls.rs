//! Shared, keyboard-accessible controls drawn with GPUI primitives.
use gpui::{
    App, ClickEvent, Div, FontWeight, Rgba, Role, Stateful, Window, WindowAppearance, div,
    prelude::*, px, rgb, svg,
};

#[derive(Clone, Copy)]
pub struct Colors {
    pub surface: Rgba,
    pub sidebar: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub line: Rgba,
    pub hover: Rgba,
    pub selected: Rgba,
    pub accent: Rgba,
    pub live: Rgba,
    pub danger: Rgba,
    pub danger_bg: Rgba,
    pub down: Rgba,
}

impl Colors {
    pub fn from(window: &Window) -> Self {
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let shade = |light, night| rgb(if dark { night } else { light });
        Self {
            surface: shade(0xffffff, 0x191f21),
            sidebar: shade(0xf8faf9, 0x13191a),
            text: shade(0x172722, 0xe9f3ee),
            muted: shade(0x586963, 0xa2b4ad),
            line: shade(0xdce5e1, 0x35423e),
            hover: shade(0xeff4f1, 0x273431),
            selected: shade(0xe4f6ed, 0x163b30),
            accent: shade(0x087452, 0x65d9ad),
            live: shade(0x099665, 0x4bd5a0),
            danger: shade(0xb22f37, 0xff939b),
            danger_bg: shade(0xfff0f0, 0x47272a),
            down: shade(0x3972bc, 0x78baff),
        }
    }
}

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}
pub fn column() -> Div {
    div().flex().flex_col().min_w_0()
}
pub fn caption(label: impl Into<String>, c: Colors) -> Div {
    div()
        .text_size(px(13.))
        .text_color(c.muted)
        .child(label.into())
}
pub fn heading(label: impl Into<String>, pts: f32) -> Div {
    div()
        .font_weight(FontWeight::BOLD)
        .text_size(px(pts))
        .child(label.into())
}
pub fn dot(color: Rgba) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

/// GPUI requires an explicit color for SVG masks, even inside a colored row.
pub enum Icon {
    Add,
    Stop,
    Copy,
    Search,
    Log,
    Up,
    Down,
    Arrow,
    Chevron,
    Close,
    Check,
    File,
    Expand,
}
pub fn icon(kind: Icon, color: Rgba) -> impl IntoElement {
    let path = match kind {
        Icon::Add => "M10 3v14M3 10h14",
        Icon::Stop => "M5 4h10q1 0 1 1v10q0 1-1 1H5q-1 0-1-1V5q0-1 1-1Z",
        Icon::Copy => "M8 7h8q1 0 1 1v8q0 1-1 1H8q-1 0-1-1V8q0-1 1-1ZM4 13H3V3h10v1",
        Icon::Search => "M14 8.5a5.5 5.5 0 1 1-11 0a5.5 5.5 0 1 1 11 0ZM13 13l4 4",
        Icon::Log => "M2 4h16v12H2ZM5 8l2 2-2 2M10 12h4",
        Icon::File => "M4 3h8l4 4v10H4ZM12 3v4h4M7 10h6M7 13h5",
        Icon::Up => "M10 17V3M4 9l6-6 6 6",
        Icon::Down => "M10 3v14M4 11l6 6 6-6",
        Icon::Arrow => "M3 10h14M11 4l6 6-6 6",
        Icon::Chevron => "M8 5l5 5-5 5",
        Icon::Expand => "M5 8l5 5 5-5",
        Icon::Close => "M5 5l10 10M5 15 15 5",
        Icon::Check => "M3 10l5 5 9-10",
    };
    let source = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><path d="{path}" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
    );
    svg()
        .data(source.as_bytes())
        .text_color(color)
        .size(px(17.))
        .flex_none()
}

#[derive(Clone, Copy)]
pub enum Kind {
    Normal,
    Primary,
    Danger,
    Confirm,
    Quiet,
    Selected,
}
pub fn button(
    id: &'static str,
    label: &'static str,
    kind: Kind,
    glyph: Option<Icon>,
    enabled: bool,
    c: Colors,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let transparent = gpui::transparent_black().into();
    let (fg, bg, border, hover) = match kind {
        Kind::Primary => (rgb(0xffffff), rgb(0x087451), rgb(0x087451), rgb(0x055c40)),
        Kind::Confirm => (rgb(0xffffff), rgb(0xb32e36), rgb(0xb32e36), rgb(0x94222b)),
        Kind::Danger => (c.danger, c.surface, c.line, c.danger_bg),
        Kind::Selected => (c.accent, c.selected, c.accent, c.selected),
        Kind::Normal => (c.text, c.surface, c.line, c.hover),
        Kind::Quiet => (c.muted, transparent, transparent, c.hover),
    };
    row()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_none()
        .h(px(34.))
        .px(px(12.))
        .gap(px(7.))
        .justify_center()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .border_1()
        .border_color(border)
        .rounded(px(7.))
        .bg(bg)
        .text_color(fg)
        .when_some(glyph, |b, glyph| b.child(icon(glyph, fg)))
        .child(label)
        .when(!enabled, |b| {
            b.opacity(0.45).aria_description("Unavailable")
        })
        .when(enabled, |b| {
            b.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus_visible(|s| s.border_color(c.down).border_2())
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.8))
                .on_click(click)
        })
}
