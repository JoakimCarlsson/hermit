//! Input injection: pointer, wheel, key and committed text for one browser.
//!
//! Positions are in device-independent pixels from the top left of the view.
//! `modifiers` are CEF event flags: shift 2, control 4, alt 8, left button 16,
//! middle button 32, right button 64, command 128.

use cef::{CefString, ImplBrowserHost, KeyEvent, KeyEventType, MouseButtonType, MouseEvent, Range};

use super::listener::PageId;
use super::pages::{note_pointer, with_host};

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// The primary button.
    Left,
    /// The wheel button.
    Middle,
    /// The secondary button.
    Right,
}

/// The kind of a key event, as CEF names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// A key went down, with its character in the same event (Windows `WM_KEYDOWN`).
    Down,
    /// A key went down; a [`KeyKind::Char`] event carries the character.
    RawDown,
    /// A key was released.
    Up,
    /// A character was typed.
    Char,
}

/// One key event for a browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyInput {
    /// What happened.
    pub kind: KeyKind,
    /// The key as a Windows virtual-key code; for [`KeyKind::Char`] the character itself.
    pub windows_key_code: i32,
    /// The platform's code for where the key sits; 0 when unknown.
    pub native_key_code: i32,
    /// CEF event flags of the modifiers held.
    pub modifiers: u32,
    /// The character typed, as a UTF-16 unit; 0 for none.
    pub character: u16,
    /// The character the key types without modifiers, as a UTF-16 unit; 0 for none.
    pub unmodified_character: u16,
}

/// Builds a CEF mouse event.
fn mouse_event(x: i32, y: i32, modifiers: u32) -> MouseEvent {
    MouseEvent { x, y, modifiers }
}

/// Maps a button to CEF's.
fn button_type(button: MouseButton) -> MouseButtonType {
    match button {
        MouseButton::Left => MouseButtonType::LEFT,
        MouseButton::Middle => MouseButtonType::MIDDLE,
        MouseButton::Right => MouseButtonType::RIGHT,
    }
}

/// Moves the pointer over `page`, or out of it when `leave` is set.
pub fn mouse_move(page: PageId, x: i32, y: i32, modifiers: u32, leave: bool) {
    note_pointer(page, x, y);
    with_host(page, |host| {
        host.send_mouse_move_event(Some(&mouse_event(x, y, modifiers)), i32::from(leave));
    });
}

/// Presses or releases a button; `click_count` is the number of quick presses this is part of.
pub fn mouse_button(
    page: PageId,
    x: i32,
    y: i32,
    button: MouseButton,
    pressed: bool,
    click_count: i32,
    modifiers: u32,
) {
    note_pointer(page, x, y);
    with_host(page, |host| {
        host.send_mouse_click_event(
            Some(&mouse_event(x, y, modifiers)),
            button_type(button),
            i32::from(!pressed),
            click_count.max(1),
        );
    });
}

/// Scrolls `page` by `delta_x` and `delta_y` pixels; positive `delta_y` scrolls up.
pub fn mouse_wheel(page: PageId, x: i32, y: i32, delta_x: i32, delta_y: i32, modifiers: u32) {
    note_pointer(page, x, y);
    with_host(page, |host| {
        host.send_mouse_wheel_event(Some(&mouse_event(x, y, modifiers)), delta_x, delta_y);
    });
}

/// Sends one key event to `page`.
pub fn key(page: PageId, input: &KeyInput) {
    let event = KeyEvent {
        type_: match input.kind {
            KeyKind::Down => KeyEventType::KEYDOWN,
            KeyKind::RawDown => KeyEventType::RAWKEYDOWN,
            KeyKind::Up => KeyEventType::KEYUP,
            KeyKind::Char => KeyEventType::CHAR,
        },
        modifiers: input.modifiers,
        windows_key_code: input.windows_key_code,
        native_key_code: input.native_key_code,
        is_system_key: 0,
        character: input.character,
        unmodified_character: input.unmodified_character,
        focus_on_editable_field: 0,
        ..Default::default()
    };
    with_host(page, |host| host.send_key_event(Some(&event)));
}

/// Types finished text into the focused field of `page`, as an input method does.
pub fn commit_text(page: PageId, text: &str) {
    let everything = Range {
        from: u32::MAX,
        to: u32::MAX,
    };
    with_host(page, |host| {
        host.ime_commit_text(Some(&CefString::from(text)), Some(&everything), 0);
    });
}

/// Shows `text` as the composition of an input method in the focused field of `page`, with the caret at its end.
///
/// Empty text ends a composition that is under way without typing anything.
pub fn compose(page: PageId, text: &str) {
    with_host(page, |host| {
        if text.is_empty() {
            host.ime_cancel_composition();
            return;
        }
        let end = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
        let caret = Range { from: end, to: end };
        let everything = Range {
            from: u32::MAX,
            to: u32::MAX,
        };
        host.ime_set_composition(
            Some(&CefString::from(text)),
            None,
            Some(&everything),
            Some(&caret),
        );
    });
}
