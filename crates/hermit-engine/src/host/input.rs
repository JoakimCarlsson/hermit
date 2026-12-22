//! Turns host messages into calls on the CEF browser. UI thread only.

use cef::{
    BrowserHost, CefString, ImplBrowser, ImplBrowserHost, ImplFrame, KeyEvent, KeyEventType,
    MouseButtonType, MouseEvent,
};
use hermit_engine::protocol::{
    Button, HostMessage, Key, KeyKind, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT, MouseButton,
    MouseMove, MouseWheel, Navigate, Resize,
};

use super::state::{self, ViewSize};

/// CEF event flag: shift is down.
const CEF_SHIFT: u32 = 1 << 1;
/// CEF event flag: control is down.
const CEF_CONTROL: u32 = 1 << 2;
/// CEF event flag: alt is down.
const CEF_ALT: u32 = 1 << 3;
/// CEF event flag: the command (meta) key is down.
const CEF_COMMAND: u32 = 1 << 7;

/// Converts protocol modifier bits to CEF event flags.
pub fn cef_flags(modifiers: u32) -> u32 {
    let table = [
        (MOD_SHIFT, CEF_SHIFT),
        (MOD_CTRL, CEF_CONTROL),
        (MOD_ALT, CEF_ALT),
        (MOD_META, CEF_COMMAND),
    ];
    table
        .iter()
        .filter(|(bit, _)| modifiers & bit != 0)
        .fold(0, |flags, (_, cef)| flags | cef)
}

/// Builds a CEF mouse event.
fn mouse_event(x: i32, y: i32, modifiers: u32) -> MouseEvent {
    MouseEvent {
        x,
        y,
        modifiers: cef_flags(modifiers),
    }
}

/// Maps a protocol button to the CEF one.
fn button_type(button: Button) -> MouseButtonType {
    match button {
        Button::Left => MouseButtonType::LEFT,
        Button::Middle => MouseButtonType::MIDDLE,
        Button::Right => MouseButtonType::RIGHT,
    }
}

/// Builds a CEF key event.
fn key_event(key: &Key) -> KeyEvent {
    let character = key.text.encode_utf16().next().unwrap_or(0);
    KeyEvent {
        type_: match key.kind {
            KeyKind::Down => KeyEventType::KEYDOWN,
            KeyKind::Up => KeyEventType::KEYUP,
            KeyKind::Char => KeyEventType::CHAR,
            KeyKind::RawDown => KeyEventType::RAWKEYDOWN,
        },
        modifiers: cef_flags(key.modifiers),
        windows_key_code: key.windows_key_code,
        native_key_code: key.native_key_code,
        is_system_key: 0,
        character,
        unmodified_character: character,
        focus_on_editable_field: 0,
        ..Default::default()
    }
}

/// Applies a resize and tells every open browser, since all tabs share one view size.
fn resize(message: &Resize) {
    if let Ok(mut view) = state::shared().view.lock() {
        *view = ViewSize {
            width: message.width.max(1),
            height: message.height.max(1),
            scale: message.device_scale_factor,
        };
    }
    state::with_every_browser(|browser| {
        if let Some(host) = browser.host() {
            host.notify_screen_info_changed();
            host.was_resized();
        }
    });
}

/// Sends a pointer movement.
fn mouse_move(host: &BrowserHost, message: MouseMove) {
    let event = mouse_event(message.x, message.y, message.modifiers);
    host.send_mouse_move_event(Some(&event), i32::from(message.leave));
}

/// Sends a button press or release.
fn mouse_button(host: &BrowserHost, message: MouseButton) {
    let event = mouse_event(message.x, message.y, message.modifiers);
    host.send_mouse_click_event(
        Some(&event),
        button_type(message.button),
        i32::from(!message.down),
        i32::try_from(message.click_count).unwrap_or(1),
    );
}

/// Sends a wheel scroll.
fn mouse_wheel(host: &BrowserHost, message: MouseWheel) {
    let event = mouse_event(message.x, message.y, message.modifiers);
    host.send_mouse_wheel_event(Some(&event), message.delta_x, message.delta_y);
}

/// Loads an address in the main frame.
fn navigate(message: &Navigate) {
    state::with_browser(|browser| {
        if let Some(frame) = browser.main_frame() {
            frame.load_url(Some(&CefString::from(message.url.as_str())));
        }
    });
}

/// Applies one host message; must run on the UI thread.
pub fn apply(message: HostMessage) {
    match message {
        HostMessage::Shutdown => state::request_shutdown("shutdown"),
        HostMessage::Navigate(message) => navigate(&message),
        HostMessage::Resize(message) => resize(&message),
        other => {
            state::with_browser(|browser| {
                let Some(host) = browser.host() else { return };
                match other {
                    HostMessage::MouseMove(message) => mouse_move(&host, message),
                    HostMessage::MouseButton(message) => mouse_button(&host, message),
                    HostMessage::MouseWheel(message) => mouse_wheel(&host, message),
                    HostMessage::Key(message) => host.send_key_event(Some(&key_event(&message))),
                    HostMessage::Focus(message) => host.set_focus(i32::from(message.focused)),
                    HostMessage::Navigate(_)
                    | HostMessage::Resize(_)
                    | HostMessage::Shutdown
                    | HostMessage::AdblockAllowlist(_) => {}
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Protocol modifier bits map onto CEF's event flags.
    #[test]
    fn modifier_bits_map_to_cef_flags() {
        assert_eq!(cef_flags(0), 0);
        assert_eq!(cef_flags(MOD_SHIFT), 2);
        assert_eq!(cef_flags(MOD_CTRL | MOD_ALT), 4 | 8);
        assert_eq!(cef_flags(MOD_META), 128);
    }

    /// A key's first UTF-16 unit becomes the CEF character.
    #[test]
    fn key_text_becomes_character() {
        let key = Key {
            kind: KeyKind::Char,
            windows_key_code: 65,
            native_key_code: 0,
            modifiers: 0,
            text: "A".into(),
        };
        assert_eq!(key_event(&key).character, 65);
    }
}
