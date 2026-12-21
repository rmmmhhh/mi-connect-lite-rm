//! Single-line Win11 Fluent text input with keyboard editing, clipboard paste
//! and IME support (`EntityInputHandler`).
//!
//! Used for editing the advertised device name in Settings, entering a manual
//! `IP:port` peer address on the Share/Clipboard pages, and typing an Android
//! package name when opening a standalone application window.

use std::ops::Range;

use gpui::{
    App, Context, ElementInputHandler, EntityInputHandler, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Render, SharedString, Styled, UTF16Selection, Window, canvas, div, px,
};

use crate::ui::{self, argb};

/// Events emitted by [`TextInput`] when the user edits or submits text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextInputEvent {
    /// Text changed (keystroke, paste, delete, or IME commit).
    Changed(String),
    /// User pressed Enter inside the input.
    Submitted(String),
}

/// Reusable single-line editable text box styled after WinUI 3 `TextBox`.
pub struct TextInput {
    focus_handle: FocusHandle,
    value: String,
    placeholder: String,
    /// Byte index of the caret within `value` (always on a UTF-8 char boundary).
    cursor: usize,
    /// Whether the entire value is selected (e.g. after Ctrl+A).
    selected_all: bool,
    /// Printable character already inserted by the WM_KEYDOWN path. Windows also
    /// posts WM_CHAR for the same key, which now reaches the registered
    /// `ElementInputHandler`; consume that echo once so real keyboards type one
    /// character, while pure WM_CHAR/IME input still inserts normally.
    pending_echo: Option<String>,
    /// Marked IME composition range in UTF-8 byte offsets, if active.
    marked_range: Option<Range<usize>>,
    id: SharedString,
}

impl gpui::EventEmitter<TextInputEvent> for TextInput {}

impl Focusable for TextInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TextInput {
    /// Creates a new single-line text input with an initial value and placeholder.
    pub fn new(
        id: impl Into<SharedString>,
        initial: impl Into<String>,
        placeholder: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = initial.into();
        let cursor = value.len();
        Self {
            focus_handle: cx.focus_handle(),
            value,
            placeholder: placeholder.into(),
            cursor,
            selected_all: false,
            pending_echo: None,
            marked_range: None,
            id: id.into(),
        }
    }

    /// Returns the current text value.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.value
    }

    /// Replaces the text and moves the caret to the end.
    ///
    /// Settings uses this to show the canonical numeric value after parsing
    /// or to restore the last valid value when submitted text is invalid.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.value = text.into();
        self.cursor = self.value.len();
        self.selected_all = false;
        self.pending_echo = None;
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        cx.notify();
    }

    fn prev_boundary(&self, index: usize) -> usize {
        self.value[..index.min(self.value.len())]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx)
    }

    fn next_boundary(&self, index: usize) -> usize {
        let clamped = index.min(self.value.len());
        self.value[clamped..]
            .chars()
            .next()
            .map_or(self.value.len(), |ch| clamped + ch.len_utf8())
    }

    fn insert_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let clean: String = text.chars().filter(|&c| c != '\r' && c != '\n').collect();
        if clean.is_empty() {
            return;
        }
        if self.selected_all {
            self.value.clear();
            self.cursor = 0;
            self.selected_all = false;
        }
        self.value.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        cx.notify();
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        if self.selected_all {
            self.value.clear();
            self.cursor = 0;
            self.selected_all = false;
            self.marked_range = None;
            cx.emit(TextInputEvent::Changed(self.value.clone()));
            cx.notify();
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let prev = self.prev_boundary(self.cursor);
        self.value.drain(prev..self.cursor);
        self.cursor = prev;
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        cx.notify();
    }

    fn delete_forward(&mut self, cx: &mut Context<Self>) {
        if self.selected_all {
            self.backspace(cx);
            return;
        }
        if self.cursor >= self.value.len() {
            return;
        }
        let next = self.next_boundary(self.cursor);
        self.value.drain(self.cursor..next);
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A previous WM_CHAR echo has either arrived or will never arrive once
        // a new key-down starts a fresh sequence.
        self.pending_echo = None;
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if ctrl {
            match key {
                "a" => {
                    self.selected_all = !self.value.is_empty();
                    self.cursor = self.value.len();
                    cx.notify();
                    return;
                }
                "c" => {
                    if !self.value.is_empty() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.value.clone()));
                    }
                    return;
                }
                "x" => {
                    if !self.value.is_empty() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.value.clone()));
                        self.value.clear();
                        self.cursor = 0;
                        self.selected_all = false;
                        cx.emit(TextInputEvent::Changed(self.value.clone()));
                        cx.notify();
                    }
                    return;
                }
                "v" => {
                    if let Some(item) = cx.read_from_clipboard()
                        && let Some(text) = item.text()
                    {
                        self.insert_text(&text, cx);
                    }
                    return;
                }
                _ => return,
            }
        }
        match key {
            "backspace" => self.backspace(cx),
            "delete" => self.delete_forward(cx),
            "left" => {
                self.selected_all = false;
                self.cursor = self.prev_boundary(self.cursor);
                cx.notify();
            }
            "right" => {
                self.selected_all = false;
                self.cursor = self.next_boundary(self.cursor);
                cx.notify();
            }
            "home" => {
                self.selected_all = false;
                self.cursor = 0;
                cx.notify();
            }
            "end" => {
                self.selected_all = false;
                self.cursor = self.value.len();
                cx.notify();
            }
            "enter" | "return" => {
                cx.emit(TextInputEvent::Submitted(self.value.clone()));
                cx.notify();
            }
            "escape" => {
                self.selected_all = false;
                window.blur(cx);
                cx.notify();
            }
            _ => {
                if let Some(ch) = &event.keystroke.key_char
                    && !ch.is_empty()
                    && !ch.chars().all(char::is_control)
                {
                    self.insert_text(ch, cx);
                    self.pending_echo = Some(ch.clone());
                }
            }
        }
    }

    fn utf8_to_utf16_offset(&self, utf8_offset: usize) -> usize {
        self.value[..utf8_offset.min(self.value.len())]
            .encode_utf16()
            .count()
    }

    fn utf16_to_utf8_offset(&self, utf16_offset: usize) -> usize {
        let mut units = 0_usize;
        for (byte_idx, ch) in self.value.char_indices() {
            if units >= utf16_offset {
                return byte_idx;
            }
            units += ch.len_utf16();
        }
        self.value.len()
    }

    fn utf16_range_to_utf8(&self, range: Range<usize>) -> Range<usize> {
        let start = self.utf16_to_utf8_offset(range.start);
        let end = self.utf16_to_utf8_offset(range.end);
        start.min(end)..start.max(end)
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.utf16_range_to_utf8(range_utf16);
        *actual_range =
            Some(self.utf8_to_utf16_offset(range.start)..self.utf8_to_utf16_offset(range.end));
        Some(self.value[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = if self.selected_all {
            0..self.utf8_to_utf16_offset(self.value.len())
        } else {
            let pos = self.utf8_to_utf16_offset(self.cursor);
            pos..pos
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|r| self.utf8_to_utf16_offset(r.start)..self.utf8_to_utf16_offset(r.end))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean: String = new_text
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .collect();
        // Windows TranslateMessage posts WM_CHAR for the same printable key
        // that WM_KEYDOWN already inserted through `key_char`. Consume exactly
        // that echo; pure WM_CHAR (including IME commits with no key_char) is
        // still inserted normally.
        if let Some(echo) = self.pending_echo.take()
            && range_utf16.is_none()
            && echo == clean
        {
            return;
        }
        let replace_range = range_utf16
            .map(|r| self.utf16_range_to_utf8(r))
            .or(self.marked_range.clone())
            .unwrap_or(if self.selected_all {
                0..self.value.len()
            } else {
                self.cursor..self.cursor
            });
        self.value.replace_range(replace_range.clone(), &clean);
        self.cursor = replace_range.start + clean.len();
        self.selected_all = false;
        self.marked_range = None;
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_echo = None;
        let clean: String = new_text
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .collect();
        let replace_range = range_utf16
            .map(|r| self.utf16_range_to_utf8(r))
            .or(self.marked_range.clone())
            .unwrap_or(if self.selected_all {
                0..self.value.len()
            } else {
                self.cursor..self.cursor
            });
        self.value.replace_range(replace_range.clone(), &clean);
        self.selected_all = false;
        if clean.is_empty() {
            self.marked_range = None;
            self.cursor = replace_range.start;
        } else {
            self.marked_range = Some(replace_range.start..replace_range.start + clean.len());
            self.cursor = new_selected_range_utf16
                .map(|r| {
                    let offset_in_new = clean.encode_utf16().take(r.end).collect::<Vec<_>>();
                    replace_range.start + String::from_utf16_lossy(&offset_in_new).len()
                })
                .unwrap_or(replace_range.start + clean.len())
                .min(self.value.len());
        }
        cx.emit(TextInputEvent::Changed(self.value.clone()));
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        bounds: gpui::Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.utf8_to_utf16_offset(self.cursor))
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let focused = self.focus_handle.is_focused(window);
        let border = if focused { p.accent } else { p.control_stroke };
        let content = if self.value.is_empty() {
            div()
                .flex()
                .flex_row()
                .items_center()
                .children(
                    focused.then(|| div().w(px(1.5)).h(px(15.)).bg(argb(p.accent)).mr(px(1.))),
                )
                .child(
                    div()
                        .text_size(px(ui::BODY.size))
                        .line_height(px(ui::BODY.line))
                        .text_color(argb(p.text_tertiary))
                        .child(self.placeholder.clone()),
                )
        } else if self.selected_all && focused {
            div()
                .px(px(2.))
                .rounded(px(2.))
                .bg(argb(p.accent))
                .text_size(px(ui::BODY.size))
                .line_height(px(ui::BODY.line))
                .text_color(argb(p.on_accent))
                .child(self.value.clone())
        } else if focused {
            let cursor = self.cursor.min(self.value.len());
            let before = self.value[..cursor].to_owned();
            let after = self.value[cursor..].to_owned();
            div()
                .flex()
                .flex_row()
                .items_center()
                .text_size(px(ui::BODY.size))
                .line_height(px(ui::BODY.line))
                .text_color(argb(p.text))
                .child(before)
                .child(div().w(px(1.5)).h(px(15.)).bg(argb(p.accent)))
                .child(after)
        } else {
            div()
                .text_size(px(ui::BODY.size))
                .line_height(px(ui::BODY.line))
                .text_color(argb(p.text))
                .text_ellipsis()
                .child(self.value.clone())
        };

        let id = self.id.clone();
        let debug_id = id.clone();
        let entity = cx.entity();
        let input_focus = self.focus_handle.clone();
        div()
            .id(id)
            .debug_selector(move || debug_id.into())
            .track_focus(&self.focus_handle)
            .key_context("TextInput")
            .relative()
            .h(px(32.))
            .w_full()
            .px(px(10.))
            .rounded(px(7.))
            .bg(argb(p.layer))
            .border_1()
            .border_color(argb(border))
            .flex()
            .items_center()
            .overflow_hidden()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    this.selected_all = false;
                    this.cursor = this.value.len();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(content)
            // Real Windows text arrives as WM_CHAR / IME composition, which the
            // platform routes to the focused `InputHandler`, not as key-down
            // events. Register the element bounds during paint so Chinese IME,
            // dead keys and keyboard layouts without `key_char` can type too.
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &input_focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .size_full(),
            )
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    #[test]
    fn text_input_supports_typing_editing_and_enter_submit() {
        let _serial = headless_serial();
        let mut cx = TestAppContext::single();
        let (view, _) = cx
            .add_window_view(|_window, cx| TextInput::new("test-input", "abc", "placeholder", cx));
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        let submitted = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sub_clone = std::sync::Arc::clone(&submitted);
        vcx.update(|window, app| {
            app.subscribe(&view, move |_, event: &TextInputEvent, _| {
                if let TextInputEvent::Submitted(val) = event {
                    sub_clone.lock().unwrap().push(val.clone());
                }
            })
            .detach();
            let focus = view.read(app).focus_handle(app);
            window.focus(&focus, app);
        });
        vcx.simulate_keystrokes("d");
        assert_eq!(vcx.read(|app| view.read(app).text().to_owned()), "abcd");
        // Windows posts WM_CHAR after the same printable WM_KEYDOWN. The echo
        // must not insert the character twice now that InputHandler is wired.
        vcx.update(|window, app| {
            view.update(app, |input, cx| {
                input.handle_key_down(
                    &KeyDownEvent {
                        keystroke: gpui::Keystroke {
                            modifiers: Modifiers::none(),
                            key: "e".to_owned(),
                            key_char: Some("e".to_owned()),
                        },
                        is_held: false,
                        prefer_character_input: false,
                    },
                    window,
                    cx,
                );
                input.replace_text_in_range(None, "e", window, cx);
            });
        });
        assert_eq!(vcx.read(|app| view.read(app).text().to_owned()), "abcde");
        // A pure WM_CHAR / IME commit (no key-down key_char) still inserts.
        vcx.update(|window, app| {
            view.update(app, |input, cx| {
                input.replace_text_in_range(None, "你", window, cx);
            });
        });
        assert_eq!(vcx.read(|app| view.read(app).text().to_owned()), "abcde你");
        vcx.simulate_keystrokes("backspace");
        assert_eq!(vcx.read(|app| view.read(app).text().to_owned()), "abcde");
        vcx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::none(),
                key: "enter".to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        assert_eq!(*submitted.lock().unwrap(), vec!["abcde".to_owned()]);
    }
}
