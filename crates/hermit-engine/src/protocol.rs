//! The hermit helper wire protocol: length-prefixed frames on stdin and stdout.
//!
//! Every message is `u32 LE payload length | u8 message type | payload`. The
//! length counts the payload only. Control messages carry compact JSON, the
//! `Shutdown` message carries nothing, and painted frames carry a fixed binary
//! header followed by raw pixels. This module has no CEF dependency.

use std::fmt;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::cli::Mode;

/// Version of the wire protocol announced in the `ready` message.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest payload a reader accepts, in bytes.
pub const MAX_PAYLOAD: usize = 256 * 1024 * 1024;

/// Size in bytes of the binary header of a frame payload.
pub const FRAME_HEADER_LEN: usize = 32;

/// Message type byte of the helper-to-host `ready` message.
pub const TYPE_READY: u8 = 0x01;
/// Message type byte of the helper-to-host `frame` message.
pub const TYPE_FRAME: u8 = 0x02;
/// Message type byte of the helper-to-host `cursor` message.
pub const TYPE_CURSOR: u8 = 0x03;
/// Message type byte of the helper-to-host `title` message.
pub const TYPE_TITLE: u8 = 0x04;
/// Message type byte of the helper-to-host `url` message.
pub const TYPE_URL: u8 = 0x05;
/// Message type byte of the helper-to-host `closed` message.
pub const TYPE_CLOSED: u8 = 0x06;
/// Message type byte of the helper-to-host `blocked` message.
pub const TYPE_BLOCKED: u8 = 0x07;

/// Message type byte of the host-to-helper `resize` message.
pub const TYPE_RESIZE: u8 = 0x81;
/// Message type byte of the host-to-helper `mouse_move` message.
pub const TYPE_MOUSE_MOVE: u8 = 0x82;
/// Message type byte of the host-to-helper `mouse_button` message.
pub const TYPE_MOUSE_BUTTON: u8 = 0x83;
/// Message type byte of the host-to-helper `mouse_wheel` message.
pub const TYPE_MOUSE_WHEEL: u8 = 0x84;
/// Message type byte of the host-to-helper `key` message.
pub const TYPE_KEY: u8 = 0x85;
/// Message type byte of the host-to-helper `focus` message.
pub const TYPE_FOCUS: u8 = 0x86;
/// Message type byte of the host-to-helper `navigate` message.
pub const TYPE_NAVIGATE: u8 = 0x87;
/// Message type byte of the host-to-helper `shutdown` message.
pub const TYPE_SHUTDOWN: u8 = 0x88;
/// Message type byte of the host-to-helper `adblock_allowlist` message.
pub const TYPE_ADBLOCK_ALLOWLIST: u8 = 0x89;

/// Modifier bit: shift is held.
pub const MOD_SHIFT: u32 = 1;
/// Modifier bit: control is held.
pub const MOD_CTRL: u32 = 2;
/// Modifier bit: alt is held.
pub const MOD_ALT: u32 = 4;
/// Modifier bit: the meta (super) key is held.
pub const MOD_META: u32 = 8;

/// Everything that can go wrong while reading, writing or decoding a message.
#[derive(Debug)]
pub enum ProtocolError {
    /// The underlying stream failed.
    Io(io::Error),
    /// The stream ended in the middle of a message.
    Truncated,
    /// A length prefix exceeded [`MAX_PAYLOAD`].
    TooLarge(usize),
    /// The message type byte is not part of the protocol.
    UnknownType(u8),
    /// A JSON payload did not parse into the expected message.
    Json(serde_json::Error),
    /// A binary payload was malformed; the text says how.
    Malformed(&'static str),
}

impl fmt::Display for ProtocolError {
    /// Writes a one-line description of the error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "protocol i/o error: {error}"),
            Self::Truncated => f.write_str("stream ended inside a message"),
            Self::TooLarge(len) => write!(f, "payload of {len} bytes exceeds the limit"),
            Self::UnknownType(kind) => write!(f, "unknown message type {kind:#04x}"),
            Self::Json(error) => write!(f, "invalid json payload: {error}"),
            Self::Malformed(what) => write!(f, "malformed payload: {what}"),
        }
    }
}

impl std::error::Error for ProtocolError {
    /// Returns the wrapped I/O or JSON error, when there is one.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ProtocolError {
    /// Wraps an I/O error.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ProtocolError {
    /// Wraps a JSON error.
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Payload of the `ready` message: where to find the helper and its CDP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    /// Protocol version, see [`PROTOCOL_VERSION`].
    pub protocol: u32,
    /// Mode the helper runs in.
    pub mode: Mode,
    /// Process id of the helper.
    pub pid: u32,
    /// TCP port of the CDP server on 127.0.0.1.
    pub cdp_port: u16,
    /// HTTP endpoint of the CDP server, `http://127.0.0.1:PORT`.
    pub cdp_endpoint: String,
    /// Browser-level websocket URL, empty when it could not be determined.
    pub ws_url: String,
    /// Width in pixels of the page view.
    pub width: u32,
    /// Height in pixels of the page view.
    pub height: u32,
}

/// Payload of the `cursor` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// CSS cursor name such as `default`, `pointer` or `text`.
    pub cursor: String,
}

/// Payload of the `title` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Title {
    /// The new page title.
    pub title: String,
}

/// Payload of the `url` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrlChange {
    /// The new address of the main frame.
    pub url: String,
}

/// Payload of the `closed` message, the last message the helper sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    /// Why the helper is going away, such as `shutdown`, `stdin-eof` or `window`.
    pub reason: String,
}

/// One tab's entry in the `blocked` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabBlocked {
    /// Chromium's browser id of the tab, stable while the tab lives.
    pub tab: i32,
    /// Address of the tab's top-level document the count belongs to.
    pub url: String,
    /// Requests the blocker cancelled since that document was requested.
    pub blocked: u64,
}

/// Payload of the `blocked` message: the counters of every tab, sent when any
/// of them changed, at most twice a second.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocked {
    /// One entry per tab the blocker has seen a document request for.
    pub tabs: Vec<TabBlocked>,
}

/// An axis-aligned rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// Pixel layout of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Four bytes per pixel: blue, green, red, alpha, with premultiplied alpha.
    Bgra8Premultiplied,
}

impl PixelFormat {
    /// Returns the numeric code stored in the frame header.
    #[must_use]
    pub fn code(self) -> u32 {
        match self {
            Self::Bgra8Premultiplied => 0,
        }
    }

    /// Looks a format up by its header code.
    #[must_use]
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Bgra8Premultiplied),
            _ => None,
        }
    }
}

/// A painted frame of the page view, always the whole view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The part of the view that changed since the previous frame.
    pub dirty: Rect,
    /// Bytes per row of `pixels`.
    pub stride: u32,
    /// Layout of `pixels`.
    pub format: PixelFormat,
    /// `height * stride` bytes of pixel data.
    pub pixels: Vec<u8>,
}

impl Frame {
    /// Builds a tightly packed frame whose dirty rectangle is the whole view.
    #[must_use]
    pub fn full(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            dirty: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            stride: width * 4,
            format: PixelFormat::Bgra8Premultiplied,
            pixels,
        }
    }

    /// Serializes the header and pixels into a frame payload.
    #[must_use]
    pub fn to_payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + self.pixels.len());
        for value in [
            self.width,
            self.height,
            self.dirty.x,
            self.dirty.y,
            self.dirty.width,
            self.dirty.height,
            self.stride,
            self.format.code(),
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&self.pixels);
        out
    }

    /// Parses a frame payload.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::Malformed`] when the header is short, the format
    /// is unknown or the pixel data is not `height * stride` bytes long.
    pub fn from_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        if payload.len() < FRAME_HEADER_LEN {
            return Err(ProtocolError::Malformed("frame header too short"));
        }
        let word = |index: usize| {
            let start = index * 4;
            u32::from_le_bytes([
                payload[start],
                payload[start + 1],
                payload[start + 2],
                payload[start + 3],
            ])
        };
        let format = PixelFormat::from_code(word(7))
            .ok_or(ProtocolError::Malformed("unknown pixel format"))?;
        let frame = Self {
            width: word(0),
            height: word(1),
            dirty: Rect {
                x: word(2),
                y: word(3),
                width: word(4),
                height: word(5),
            },
            stride: word(6),
            format,
            pixels: payload[FRAME_HEADER_LEN..].to_vec(),
        };
        let expected = u64::from(frame.height) * u64::from(frame.stride);
        if frame.pixels.len() as u64 != expected {
            return Err(ProtocolError::Malformed("pixel data length mismatch"));
        }
        Ok(frame)
    }
}

/// A message sent by the helper to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperMessage {
    /// The helper is up and CDP is listening.
    Ready(Ready),
    /// A painted frame (offscreen mode only).
    Frame(Frame),
    /// The mouse cursor should change.
    Cursor(Cursor),
    /// The page title changed.
    Title(Title),
    /// The main frame address changed.
    Url(UrlChange),
    /// The helper is shutting down; nothing follows.
    Closed(Closed),
    /// How many requests the blocker cancelled in each tab (only with the blocker on).
    Blocked(Blocked),
}

/// Mouse button of a `mouse_button` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    /// The primary button.
    Left,
    /// The wheel button.
    Middle,
    /// The secondary button.
    Right,
}

/// Kind of a `key` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyKind {
    /// A key went down and the page may also get a character for it.
    Down,
    /// A key went up.
    Up,
    /// A character was typed; `text` carries it.
    Char,
    /// A key went down without generating a character.
    RawDown,
}

/// Payload of the `resize` message.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Resize {
    /// New view width in device-independent pixels.
    pub width: u32,
    /// New view height in device-independent pixels.
    pub height: u32,
    /// Device scale factor, 1.0 for a standard display.
    #[serde(default = "default_scale")]
    pub device_scale_factor: f32,
}

/// Payload of the `mouse_move` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseMove {
    /// Horizontal position in view pixels.
    pub x: i32,
    /// Vertical position in view pixels.
    pub y: i32,
    /// Modifier bits, see [`MOD_SHIFT`] and friends.
    #[serde(default)]
    pub modifiers: u32,
    /// True when the pointer left the view.
    #[serde(default)]
    pub leave: bool,
}

/// Payload of the `mouse_button` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseButton {
    /// Horizontal position in view pixels.
    pub x: i32,
    /// Vertical position in view pixels.
    pub y: i32,
    /// The button that changed.
    pub button: Button,
    /// True for a press, false for a release.
    pub down: bool,
    /// Click count, 1 for a single click.
    #[serde(default = "default_clicks")]
    pub click_count: u32,
    /// Modifier bits.
    #[serde(default)]
    pub modifiers: u32,
}

/// Payload of the `mouse_wheel` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MouseWheel {
    /// Horizontal position in view pixels.
    pub x: i32,
    /// Vertical position in view pixels.
    pub y: i32,
    /// Horizontal scroll in pixels, positive to the right.
    pub delta_x: i32,
    /// Vertical scroll in pixels, positive upwards.
    pub delta_y: i32,
    /// Modifier bits.
    #[serde(default)]
    pub modifiers: u32,
}

/// Payload of the `key` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    /// Which keyboard event this is.
    pub kind: KeyKind,
    /// Windows virtual key code.
    #[serde(default)]
    pub windows_key_code: i32,
    /// Platform scancode.
    #[serde(default)]
    pub native_key_code: i32,
    /// Modifier bits.
    #[serde(default)]
    pub modifiers: u32,
    /// Text the key produces, empty for non-printing keys.
    #[serde(default)]
    pub text: String,
}

/// Payload of the `focus` message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    /// True when the view gained focus.
    pub focused: bool,
}

/// Payload of the `navigate` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigate {
    /// Address to load in the main frame.
    pub url: String,
}

/// Payload of the `adblock_allowlist` message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdblockAllowlist {
    /// The complete list of sites on which nothing is blocked: hosts such as
    /// `example.com`, which also covers `www.example.com` and every other
    /// subdomain. Replaces the previous list; empty clears it.
    pub sites: Vec<String>,
}

/// A message sent by the host to the helper.
#[derive(Debug, Clone, PartialEq)]
pub enum HostMessage {
    /// Change the size of the view.
    Resize(Resize),
    /// Move the pointer.
    MouseMove(MouseMove),
    /// Press or release a mouse button.
    MouseButton(MouseButton),
    /// Scroll the wheel.
    MouseWheel(MouseWheel),
    /// Send a keyboard event.
    Key(Key),
    /// Give or take keyboard focus.
    Focus(Focus),
    /// Load an address.
    Navigate(Navigate),
    /// Replace the sites on which the blocker is off.
    AdblockAllowlist(AdblockAllowlist),
    /// Close the browser and exit.
    Shutdown,
}

/// Returns the default device scale factor of a `resize` message.
fn default_scale() -> f32 {
    1.0
}

/// Returns the default click count of a `mouse_button` message.
fn default_clicks() -> u32 {
    1
}

/// Serializes a JSON payload.
fn json<T: Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

/// Parses a JSON payload.
fn parse<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtocolError> {
    Ok(serde_json::from_slice(payload)?)
}

impl HelperMessage {
    /// Returns the type byte and payload of this message.
    #[must_use]
    pub fn to_parts(&self) -> (u8, Vec<u8>) {
        match self {
            Self::Ready(value) => (TYPE_READY, json(value)),
            Self::Frame(value) => (TYPE_FRAME, value.to_payload()),
            Self::Cursor(value) => (TYPE_CURSOR, json(value)),
            Self::Title(value) => (TYPE_TITLE, json(value)),
            Self::Url(value) => (TYPE_URL, json(value)),
            Self::Closed(value) => (TYPE_CLOSED, json(value)),
            Self::Blocked(value) => (TYPE_BLOCKED, json(value)),
        }
    }

    /// Rebuilds a message from its type byte and payload.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::UnknownType`] for a type that is not a helper
    /// message, and [`ProtocolError::Json`] or [`ProtocolError::Malformed`] when
    /// the payload does not parse.
    pub fn from_parts(kind: u8, payload: &[u8]) -> Result<Self, ProtocolError> {
        match kind {
            TYPE_READY => Ok(Self::Ready(parse(payload)?)),
            TYPE_FRAME => Ok(Self::Frame(Frame::from_payload(payload)?)),
            TYPE_CURSOR => Ok(Self::Cursor(parse(payload)?)),
            TYPE_TITLE => Ok(Self::Title(parse(payload)?)),
            TYPE_URL => Ok(Self::Url(parse(payload)?)),
            TYPE_CLOSED => Ok(Self::Closed(parse(payload)?)),
            TYPE_BLOCKED => Ok(Self::Blocked(parse(payload)?)),
            other => Err(ProtocolError::UnknownType(other)),
        }
    }
}

impl HostMessage {
    /// Returns the type byte and payload of this message.
    #[must_use]
    pub fn to_parts(&self) -> (u8, Vec<u8>) {
        match self {
            Self::Resize(value) => (TYPE_RESIZE, json(value)),
            Self::MouseMove(value) => (TYPE_MOUSE_MOVE, json(value)),
            Self::MouseButton(value) => (TYPE_MOUSE_BUTTON, json(value)),
            Self::MouseWheel(value) => (TYPE_MOUSE_WHEEL, json(value)),
            Self::Key(value) => (TYPE_KEY, json(value)),
            Self::Focus(value) => (TYPE_FOCUS, json(value)),
            Self::Navigate(value) => (TYPE_NAVIGATE, json(value)),
            Self::Shutdown => (TYPE_SHUTDOWN, Vec::new()),
            Self::AdblockAllowlist(value) => (TYPE_ADBLOCK_ALLOWLIST, json(value)),
        }
    }

    /// Rebuilds a message from its type byte and payload.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError::UnknownType`] for a type that is not a host
    /// message, and [`ProtocolError::Json`] when the payload does not parse.
    pub fn from_parts(kind: u8, payload: &[u8]) -> Result<Self, ProtocolError> {
        match kind {
            TYPE_RESIZE => Ok(Self::Resize(parse(payload)?)),
            TYPE_MOUSE_MOVE => Ok(Self::MouseMove(parse(payload)?)),
            TYPE_MOUSE_BUTTON => Ok(Self::MouseButton(parse(payload)?)),
            TYPE_MOUSE_WHEEL => Ok(Self::MouseWheel(parse(payload)?)),
            TYPE_KEY => Ok(Self::Key(parse(payload)?)),
            TYPE_FOCUS => Ok(Self::Focus(parse(payload)?)),
            TYPE_NAVIGATE => Ok(Self::Navigate(parse(payload)?)),
            TYPE_SHUTDOWN => Ok(Self::Shutdown),
            TYPE_ADBLOCK_ALLOWLIST => Ok(Self::AdblockAllowlist(parse(payload)?)),
            other => Err(ProtocolError::UnknownType(other)),
        }
    }
}

/// Writes one raw frame: length, type byte, payload.
///
/// # Errors
///
/// Returns [`ProtocolError::TooLarge`] when the payload exceeds [`MAX_PAYLOAD`]
/// and [`ProtocolError::Io`] when the writer fails.
pub fn write_raw<W: Write>(writer: &mut W, kind: u8, payload: &[u8]) -> Result<(), ProtocolError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(ProtocolError::TooLarge(payload.len()));
    }
    let mut buffer = Vec::with_capacity(5 + payload.len());
    buffer.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buffer.push(kind);
    buffer.extend_from_slice(payload);
    writer.write_all(&buffer)?;
    writer.flush()?;
    Ok(())
}

/// Reads one raw frame, returning `None` on a clean end of stream.
///
/// # Errors
///
/// Returns [`ProtocolError::Truncated`] when the stream ends inside a frame,
/// [`ProtocolError::TooLarge`] for an oversized length and
/// [`ProtocolError::Io`] for any other read failure.
pub fn read_raw<R: Read>(reader: &mut R) -> Result<Option<(u8, Vec<u8>)>, ProtocolError> {
    let mut head = [0u8; 5];
    let mut filled = 0;
    while filled < head.len() {
        let count = reader.read(&mut head[filled..])?;
        if count == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(ProtocolError::Truncated)
            };
        }
        filled += count;
    }
    let length = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if length > MAX_PAYLOAD {
        return Err(ProtocolError::TooLarge(length));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            ProtocolError::Truncated
        } else {
            ProtocolError::Io(error)
        }
    })?;
    Ok(Some((head[4], payload)))
}

/// Writes a helper message to the host.
///
/// # Errors
///
/// See [`write_raw`].
pub fn write_helper<W: Write>(
    writer: &mut W,
    message: &HelperMessage,
) -> Result<(), ProtocolError> {
    let (kind, payload) = message.to_parts();
    write_raw(writer, kind, &payload)
}

/// Writes a host message to the helper.
///
/// # Errors
///
/// See [`write_raw`].
pub fn write_host<W: Write>(writer: &mut W, message: &HostMessage) -> Result<(), ProtocolError> {
    let (kind, payload) = message.to_parts();
    write_raw(writer, kind, &payload)
}

/// Reads the next helper message, `None` on a clean end of stream.
///
/// # Errors
///
/// See [`read_raw`] and [`HelperMessage::from_parts`].
pub fn read_helper<R: Read>(reader: &mut R) -> Result<Option<HelperMessage>, ProtocolError> {
    match read_raw(reader)? {
        Some((kind, payload)) => Ok(Some(HelperMessage::from_parts(kind, &payload)?)),
        None => Ok(None),
    }
}

/// Reads the next host message, `None` on a clean end of stream.
///
/// # Errors
///
/// See [`read_raw`] and [`HostMessage::from_parts`].
pub fn read_host<R: Read>(reader: &mut R) -> Result<Option<HostMessage>, ProtocolError> {
    match read_raw(reader)? {
        Some((kind, payload)) => Ok(Some(HostMessage::from_parts(kind, &payload)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends a helper message through a byte buffer and returns what came out.
    fn helper_round_trip(message: &HelperMessage) -> HelperMessage {
        let mut wire = Vec::new();
        write_helper(&mut wire, message).unwrap();
        let mut cursor = io::Cursor::new(wire);
        let back = read_helper(&mut cursor).unwrap().unwrap();
        assert!(read_helper(&mut cursor).unwrap().is_none());
        back
    }

    /// Sends a host message through a byte buffer and returns what came out.
    fn host_round_trip(message: &HostMessage) -> HostMessage {
        let mut wire = Vec::new();
        write_host(&mut wire, message).unwrap();
        let mut cursor = io::Cursor::new(wire);
        let back = read_host(&mut cursor).unwrap().unwrap();
        assert!(read_host(&mut cursor).unwrap().is_none());
        back
    }

    /// Every helper-to-host message survives encode and decode unchanged.
    #[test]
    fn helper_messages_round_trip() {
        let messages = vec![
            HelperMessage::Ready(Ready {
                protocol: PROTOCOL_VERSION,
                mode: Mode::Offscreen,
                pid: 42,
                cdp_port: 9222,
                cdp_endpoint: "http://127.0.0.1:9222".into(),
                ws_url: "ws://127.0.0.1:9222/devtools/browser/abc".into(),
                width: 800,
                height: 600,
            }),
            HelperMessage::Frame(Frame {
                width: 2,
                height: 2,
                dirty: Rect {
                    x: 1,
                    y: 0,
                    width: 1,
                    height: 2,
                },
                stride: 8,
                format: PixelFormat::Bgra8Premultiplied,
                pixels: (0..16).collect(),
            }),
            HelperMessage::Cursor(Cursor {
                cursor: "pointer".into(),
            }),
            HelperMessage::Title(Title {
                title: "Ünïcode \"title\"".into(),
            }),
            HelperMessage::Url(UrlChange {
                url: "https://example.com/".into(),
            }),
            HelperMessage::Closed(Closed {
                reason: "shutdown".into(),
            }),
            HelperMessage::Blocked(Blocked {
                tabs: vec![TabBlocked {
                    tab: 3,
                    url: "https://example.com/".into(),
                    blocked: 12,
                }],
            }),
        ];
        for message in messages {
            assert_eq!(helper_round_trip(&message), message);
        }
    }

    /// Every host-to-helper message survives encode and decode unchanged.
    #[test]
    fn host_messages_round_trip() {
        let messages = vec![
            HostMessage::Resize(Resize {
                width: 1280,
                height: 720,
                device_scale_factor: 2.0,
            }),
            HostMessage::MouseMove(MouseMove {
                x: -3,
                y: 40,
                modifiers: MOD_SHIFT,
                leave: true,
            }),
            HostMessage::MouseButton(MouseButton {
                x: 5,
                y: 6,
                button: Button::Right,
                down: true,
                click_count: 2,
                modifiers: MOD_CTRL | MOD_ALT,
            }),
            HostMessage::MouseWheel(MouseWheel {
                x: 1,
                y: 2,
                delta_x: 0,
                delta_y: -120,
                modifiers: MOD_META,
            }),
            HostMessage::Key(Key {
                kind: KeyKind::RawDown,
                windows_key_code: 65,
                native_key_code: 38,
                modifiers: 0,
                text: "a".into(),
            }),
            HostMessage::Focus(Focus { focused: true }),
            HostMessage::Navigate(Navigate {
                url: "https://example.org/".into(),
            }),
            HostMessage::AdblockAllowlist(AdblockAllowlist {
                sites: vec!["example.com".into(), "news.example.org".into()],
            }),
            HostMessage::Shutdown,
        ];
        for message in messages {
            assert_eq!(host_round_trip(&message), message);
        }
    }

    /// Optional JSON fields fall back to their documented defaults.
    #[test]
    fn host_message_defaults_apply() {
        let message = HostMessage::from_parts(TYPE_RESIZE, br#"{"width":10,"height":20}"#).unwrap();
        assert_eq!(
            message,
            HostMessage::Resize(Resize {
                width: 10,
                height: 20,
                device_scale_factor: 1.0,
            })
        );
        let click = HostMessage::from_parts(
            TYPE_MOUSE_BUTTON,
            br#"{"x":1,"y":2,"button":"left","down":false}"#,
        )
        .unwrap();
        assert!(matches!(
            click,
            HostMessage::MouseButton(MouseButton {
                click_count: 1,
                modifiers: 0,
                ..
            })
        ));
    }

    /// Several messages written back to back are read back in order.
    #[test]
    fn stream_of_messages_keeps_order() {
        let mut wire = Vec::new();
        write_host(&mut wire, &HostMessage::Focus(Focus { focused: false })).unwrap();
        write_host(&mut wire, &HostMessage::Shutdown).unwrap();
        let mut cursor = io::Cursor::new(wire);
        assert_eq!(
            read_host(&mut cursor).unwrap(),
            Some(HostMessage::Focus(Focus { focused: false }))
        );
        assert_eq!(read_host(&mut cursor).unwrap(), Some(HostMessage::Shutdown));
        assert_eq!(read_host(&mut cursor).unwrap(), None);
    }

    /// The wire layout is length (LE), type byte, payload.
    #[test]
    fn wire_layout_is_length_type_payload() {
        let mut wire = Vec::new();
        write_host(&mut wire, &HostMessage::Shutdown).unwrap();
        assert_eq!(wire, vec![0, 0, 0, 0, TYPE_SHUTDOWN]);
        let mut wire = Vec::new();
        write_host(&mut wire, &HostMessage::Focus(Focus { focused: true })).unwrap();
        let payload = br#"{"focused":true}"#;
        assert_eq!(&wire[..4], &(payload.len() as u32).to_le_bytes());
        assert_eq!(wire[4], TYPE_FOCUS);
        assert_eq!(&wire[5..], payload);
    }

    /// A stream cut inside a frame is reported as truncated.
    #[test]
    fn truncated_stream_is_an_error() {
        let mut wire = Vec::new();
        write_host(
            &mut wire,
            &HostMessage::Navigate(Navigate { url: "x".into() }),
        )
        .unwrap();
        wire.truncate(wire.len() - 1);
        let result = read_host(&mut io::Cursor::new(wire));
        assert!(matches!(result, Err(ProtocolError::Truncated)));
        let result = read_host(&mut io::Cursor::new(vec![1, 0]));
        assert!(matches!(result, Err(ProtocolError::Truncated)));
    }

    /// Unknown types and oversized lengths are rejected.
    #[test]
    fn bad_frames_are_rejected() {
        let result = HostMessage::from_parts(0x7f, b"");
        assert!(matches!(result, Err(ProtocolError::UnknownType(0x7f))));
        let mut wire = u32::MAX.to_le_bytes().to_vec();
        wire.push(TYPE_FOCUS);
        let result = read_raw(&mut io::Cursor::new(wire));
        assert!(matches!(result, Err(ProtocolError::TooLarge(_))));
    }

    /// A frame whose pixel data does not match its header is malformed.
    #[test]
    fn frame_with_wrong_pixel_length_is_malformed() {
        let mut payload = Frame::full(2, 2, vec![0; 16]).to_payload();
        payload.pop();
        assert!(matches!(
            Frame::from_payload(&payload),
            Err(ProtocolError::Malformed(_))
        ));
        assert!(matches!(
            Frame::from_payload(&[0; 5]),
            Err(ProtocolError::Malformed(_))
        ));
    }

    /// The frame header is eight little-endian words in the documented order.
    #[test]
    fn frame_header_layout_is_fixed() {
        let frame = Frame::full(3, 1, vec![9; 12]);
        let payload = frame.to_payload();
        assert_eq!(payload.len(), FRAME_HEADER_LEN + 12);
        assert_eq!(&payload[0..4], &3u32.to_le_bytes());
        assert_eq!(&payload[4..8], &1u32.to_le_bytes());
        assert_eq!(&payload[24..28], &12u32.to_le_bytes());
        assert_eq!(&payload[28..32], &0u32.to_le_bytes());
    }
}
