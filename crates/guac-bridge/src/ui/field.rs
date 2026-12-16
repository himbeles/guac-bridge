//! Single-line editor using GPUI's platform input handler. Editing offsets are
//! UTF-8 bytes internally and UTF-16 at the native IME boundary.
use crate::controls::{Colors, Icon, icon, row};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, Point, Role, ShapedLine, SharedString, TextAlign, TextRun, UTF16Selection, Window,
    canvas, div, fill, point, prelude::*, px, size,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub type Input = Entity<Field>;

pub struct Field {
    pub focus: FocusHandle,
    pub text: String,
    label: &'static str,
    pub(super) hint: &'static str,
    secret: bool,
    search: bool,
    anchor: usize,
    cursor: usize,
    marked: Option<Range<usize>>,
    dragging: bool,
    layout: Option<(ShapedLine, Point<Pixels>)>,
    scroll: Pixels,
}

fn byte_at_utf16(s: &str, units: usize) -> usize {
    let mut count = 0;
    for (byte, ch) in s.char_indices() {
        if count >= units {
            return byte;
        }
        count += ch.len_utf16();
    }
    s.len()
}

fn visible(text: &str, secret: bool) -> String {
    if secret {
        "•".repeat(text.chars().count())
    } else {
        text.to_owned()
    }
}

impl Field {
    pub fn new(label: &'static str, hint: &'static str, text: &str, cx: &mut App) -> Input {
        cx.new(|cx| Self {
            focus: cx.focus_handle().tab_stop(true),
            text: text.into(),
            label,
            hint,
            secret: false,
            search: false,
            anchor: text.len(),
            cursor: text.len(),
            marked: None,
            dragging: false,
            layout: None,
            scroll: px(0.),
        })
    }

    pub fn password(label: &'static str, cx: &mut App) -> Input {
        let field = Self::new(label, "Use saved password", "", cx);
        field.update(cx, |f, _| f.secret = true);
        field
    }

    pub fn search(cx: &mut App) -> Input {
        let field = Self::new("Filter bridges", "Filter bridges", "", cx);
        field.update(cx, |f, _| f.search = true);
        field
    }

    pub fn set(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.cursor = self.text.len();
        self.marked = None;
        self.replace_text_in_range(None, text, window, cx);
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    fn byte_range(&self, range: Range<usize>) -> Range<usize> {
        let start = byte_at_utf16(&self.text, range.start);
        start..byte_at_utf16(&self.text, range.end).max(start)
    }
    fn to_native(&self, range: Range<usize>) -> Range<usize> {
        let offset = |end| self.text[..end].encode_utf16().count();
        offset(range.start)..offset(range.end)
    }
    fn display_offset(&self, byte: usize) -> usize {
        if self.secret {
            self.text[..byte].chars().count() * '•'.len_utf8()
        } else {
            byte
        }
    }
    fn hit(&self, x: Pixels) -> usize {
        let Some((line, origin)) = &self.layout else {
            return self.text.len();
        };
        let index = line.closest_index_for_x(x - origin.x);
        if self.secret {
            self.text
                .char_indices()
                .nth(index / '•'.len_utf8())
                .map_or(self.text.len(), |(i, _)| i)
        } else {
            self.text.floor_char_boundary(index.min(self.text.len()))
        }
    }

    fn select(&mut self, byte: usize, extend: bool, window: &Window, cx: &mut Context<Self>) {
        self.cursor = byte;
        if !extend {
            self.anchor = byte;
        }
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.dragging = true;
        if event.click_count > 1 {
            self.anchor = 0;
            self.select(self.text.len(), true, window, cx);
        } else {
            self.select(
                self.hit(event.position.x),
                event.modifiers.shift,
                window,
                cx,
            );
        }
    }
    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging {
            self.select(self.hit(event.position.x), true, window, cx);
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let shortcut = if cfg!(target_os = "macos") {
            mods.platform
        } else {
            mods.control
        };
        let selection = self.selection();
        match key {
            "a" if shortcut => {
                self.anchor = 0;
                self.select(self.text.len(), true, window, cx);
            }
            "c" | "x" if shortcut => {
                if !self.secret && !selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[selection].into()));
                    if key == "x" {
                        self.replace_text_in_range(None, "", window, cx);
                    }
                }
            }
            "v" if shortcut => {
                if let Some(item) = cx.read_from_clipboard() {
                    self.paste(item, window, cx);
                }
            }
            "home" => self.select(0, mods.shift, window, cx),
            "end" => self.select(self.text.len(), mods.shift, window, cx),
            "left" | "right" | "backspace" | "delete" => {
                let left = matches!(key, "left" | "backspace");
                let deleting = matches!(key, "backspace" | "delete");
                let at = if !mods.shift && !selection.is_empty() {
                    if left { selection.start } else { selection.end }
                } else if shortcut {
                    if left { 0 } else { self.text.len() }
                } else if left {
                    self.text[..self.cursor]
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(i, _)| i)
                } else {
                    self.cursor
                        + self.text[self.cursor..]
                            .graphemes(true)
                            .next()
                            .map_or(0, str::len)
                };
                if deleting {
                    if selection.is_empty() {
                        self.anchor = at;
                    }
                    self.replace_text_in_range(None, "", window, cx);
                } else {
                    self.select(at, mods.shift, window, cx);
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn replace(&mut self, range: Option<Range<usize>>, new_text: &str) -> Range<usize> {
        let replace = range
            .map(|r| self.byte_range(r))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let text: String = new_text.chars().filter(|ch| !ch.is_control()).collect();
        let end = replace.start + text.len();
        self.text.replace_range(replace.clone(), &text);
        self.marked = None;
        self.anchor = end;
        self.cursor = end;
        self.layout = None;
        replace.start..end
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let c = Colors::from(window);
        let style = window.text_style();
        let text: SharedString = if self.text.is_empty() {
            self.hint.into()
        } else {
            visible(&self.text, self.secret).into()
        };
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color: if self.text.is_empty() {
                c.muted
            } else {
                c.text
            }
            .into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(text, px(14.), &[run], None);
        let caret_x = line.x_for_index(self.display_offset(self.cursor));
        let focused = self.focus.is_focused(window);
        let width = bounds.size.width - px(2.);
        self.scroll = if focused {
            self.scroll.min(caret_x).max(caret_x - width).max(px(0.))
        } else {
            px(0.)
        };
        let origin = point(bounds.left() - self.scroll, bounds.top());
        let rect = |range: Range<usize>| {
            Bounds::from_corners(
                point(
                    origin.x + line.x_for_index(self.display_offset(range.start)),
                    bounds.top(),
                ),
                point(
                    origin.x + line.x_for_index(self.display_offset(range.end)),
                    bounds.bottom(),
                ),
            )
        };
        if focused {
            if self.anchor == self.cursor {
                window.paint_quad(fill(
                    Bounds::new(
                        point(origin.x + caret_x, origin.y),
                        size(px(1.5), bounds.size.height),
                    ),
                    c.accent,
                ));
            } else {
                window.paint_quad(fill(rect(self.selection()), c.selected));
            }
            if let Some(marked) = &self.marked {
                let mut underline = rect(marked.clone());
                underline.origin.y = bounds.bottom() - px(1.);
                underline.size.height = px(1.);
                window.paint_quad(fill(underline, c.accent));
            }
        }
        let _ = line.paint(
            origin,
            bounds.size.height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
        self.layout = Some((line, origin));
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.byte_range(range);
        *adjusted = Some(self.to_native(range.clone()));
        let s = &self.text[range];
        Some(if self.secret {
            "•".repeat(s.encode_utf16().count())
        } else {
            s.to_owned()
        })
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_native(self.selection()),
            reversed: self.anchor > self.cursor,
        })
    }
    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.byte_range(range);
        self.anchor = range.start;
        self.select(range.end, true, window, cx);
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|r| self.to_native(r))
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = self.replace(range, text);
        if let Some(selection) = selected {
            let text = &self.text[inserted.clone()];
            self.anchor = inserted.start + byte_at_utf16(text, selection.start);
            self.cursor = inserted.start + byte_at_utf16(text, selection.end);
        }
        self.marked = (!inserted.is_empty()).then_some(inserted);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin) = self.layout.as_ref()?;
        let range = self.byte_range(range);
        let x = |byte| origin.x + line.x_for_index(self.display_offset(byte));
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.text[..self.hit(point.x)].encode_utf16().count())
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::from(window);
        let field = cx.entity();
        row()
            .id("field")
            .track_focus(&self.focus)
            .role(if self.secret {
                Role::PasswordInput
            } else {
                Role::TextInput
            })
            .aria_label(self.label)
            .aria_placeholder(self.hint)
            .aria_value(visible(&self.text, self.secret))
            .cursor(CursorStyle::IBeam)
            .text_color(c.muted)
            .h(px(36.))
            .w_full()
            .min_w_0()
            .flex_none()
            .border_1()
            .border_color(c.line)
            .rounded(px(7.))
            .bg(c.surface)
            .focus(move |s| s.border_color(c.accent))
            .px(px(10.))
            .gap(px(7.))
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|f, _, _, _| f.dragging = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|f, _, _, _| f.dragging = false),
            )
            .when(self.search, |b| b.child(icon(Icon::Search, c.muted)))
            .child(
                div().overflow_hidden().flex_1().h(px(20.)).child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            let focus = field.read(cx).focus.clone();
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, field.clone()),
                                cx,
                            );
                            field.update(cx, |f, cx| f.paint(bounds, window, cx));
                        },
                    )
                    .size_full(),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_offsets_and_masking_handle_unicode() {
        let s = "a🐸ü";
        assert_eq!(byte_at_utf16(s, 1), 1);
        assert_eq!(byte_at_utf16(s, 3), 5);
        assert_eq!(byte_at_utf16(s, 40), s.len());
        assert_eq!(visible(s, true), "•••");
        assert_eq!(visible(s, false), s);
    }
}
