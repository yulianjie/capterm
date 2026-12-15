use std::collections::HashMap;

use gpui_kit::*;
use tokio::sync::mpsc::error::TrySendError;

use super::{ViewerEvent, VncViewer};
use crate::vnc::{Input, MAX_CLIPBOARD_BYTES};

#[derive(Default)]
pub(super) struct Controls {
    keys: HashMap<String, u32>,
    modifiers: Modifiers,
    pub(super) capslock: Option<bool>,
    buttons: u8,
    position: (u16, u16),
    scroll: Point<f32>,
}

const SHIFT: u32 = 0xffe1;
const CONTROL: u32 = 0xffe3;
const CAPS_LOCK: u32 = 0xffe5;
const ALT: u32 = 0xffe9;
const SUPER: u32 = 0xffeb;

const WHEEL_UP: u8 = 1 << 3;
const WHEEL_DOWN: u8 = 1 << 4;
const WHEEL_LEFT: u8 = 1 << 5;
const WHEEL_RIGHT: u8 = 1 << 6;
const INPUT_TRANSITION_RESERVE: usize = 64;

impl Controls {
    pub(super) fn dragging(&self) -> bool {
        self.buttons != 0
    }
}

impl VncViewer {
    pub(super) fn send_control(&mut self, input: Input, cx: &mut Context<Self>) {
        if let Some(sender) = &self.input
            && let Err(TrySendError::Full(_)) = sender.try_send(input)
        {
            self.fail("VNC 连接无法及时发送输入事件".into(), cx);
        }
    }

    pub(super) fn send_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(clipboard_text) else {
            self.show_notice("本地剪贴板中没有可发送的文本", cx);
            return false;
        };
        let text = if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text
        };
        if text.len() >= MAX_CLIPBOARD_BYTES
            || text.len() + text.matches('\n').count() + 1 > MAX_CLIPBOARD_BYTES
        {
            self.show_notice("本地剪贴板文本超过 1 MiB，未发送", cx);
            return false;
        }
        self.send_control(Input::Clipboard(text), cx);
        true
    }

    fn send_motion(&self, input: Input) {
        if let Some(sender) = &self.input
            && sender.capacity() > INPUT_TRANSITION_RESERVE
        {
            // Keep space in the queue for button transitions and key releases.
            let _ = sender.try_send(input);
        }
    }

    fn send_pulse(&self, pressed: Input, released: Input) {
        if let Some(sender) = &self.input
            && sender.capacity() >= INPUT_TRANSITION_RESERVE + 2
            && let Ok(mut pair) = sender.try_reserve_many(2)
        {
            pair.next().unwrap().send(pressed);
            pair.next().unwrap().send(released);
        }
    }

    pub(super) fn release_controls(&mut self, cx: &mut Context<Self>) {
        for keysym in std::mem::take(&mut self.controls.keys).into_values() {
            self.send_control(
                Input::Key {
                    keysym,
                    down: false,
                },
                cx,
            );
        }
        self.sync_modifiers(Modifiers::default(), cx);
        let controls = std::mem::take(&mut self.controls);
        if controls.buttons != 0 {
            self.send_control(pointer(0, controls.position), cx);
        }
    }

    fn sync_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        if self.input.is_none() {
            return;
        }
        let previous = std::mem::replace(&mut self.controls.modifiers, modifiers);
        for (keysym, was_down, down) in [
            (SHIFT, previous.shift, modifiers.shift),
            (CONTROL, previous.control, modifiers.control),
            (ALT, previous.alt, modifiers.alt),
            (SUPER, previous.platform, modifiers.platform),
        ] {
            if was_down != down {
                self.send_control(Input::Key { keysym, down }, cx);
            }
        }
    }

    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.default_prevented() || !self.is_focused(window) {
            return;
        }
        let key = &event.keystroke;
        if key.key == "f11" && !key.modifiers.modified() && self.phase == super::Phase::Connected {
            if !event.is_held {
                cx.emit(ViewerEvent::ToggleFullscreen);
            }
        } else if self.can_reconnect() && key.key == "enter" && !key.modifiers.modified() {
            if !event.is_held {
                cx.emit(ViewerEvent::Reconnect);
            }
        } else if self.image.is_some() {
            let identity = key.key.to_ascii_lowercase();
            let previous = self.controls.keys.get(&identity).copied().or_else(|| {
                event
                    .is_held
                    .then(|| shifted_alias(&identity))
                    .flatten()
                    .and_then(|alias| self.controls.keys.get(alias).copied())
            });
            let Some(keysym) = previous.or_else(|| keysym(key)) else {
                return;
            };
            let mut modifiers = key.modifiers | window.modifiers();
            if event.prefer_character_input && key.key_char.is_some() {
                // AltGr can be reported as Ctrl+Alt when the key generated text.
                modifiers.control = false;
                modifiers.alt = false;
            }
            // Queue the clipboard ahead of the paste keystroke on the same stream.
            if self.share_clipboard
                && is_paste(&identity, modifiers)
                && previous.is_none()
                && !self.send_clipboard(cx)
            {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            self.sync_modifiers(modifiers, cx);
            let input = Input::Key { keysym, down: true };
            if previous.is_some() {
                self.send_motion(input);
            } else if self.input.is_some() {
                self.controls.keys.insert(identity, keysym);
                self.send_control(input, cx);
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let identity = event.keystroke.key.to_ascii_lowercase();
        let previous = self.controls.keys.remove(&identity).or_else(|| {
            shifted_alias(&identity).and_then(|alias| self.controls.keys.remove(alias))
        });
        if let Some(keysym) = previous {
            self.send_control(
                Input::Key {
                    keysym,
                    down: false,
                },
                cx,
            );
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.image.is_none() || !self.is_focused(window) {
            return;
        }
        self.sync_modifiers(event.modifiers, cx);
        let capslock = event.capslock.on;
        if self
            .controls
            .capslock
            .replace(capslock)
            .is_some_and(|was_on| was_on != capslock)
        {
            self.send_pulse(
                Input::Key {
                    keysym: CAPS_LOCK,
                    down: true,
                },
                Input::Key {
                    keysym: CAPS_LOCK,
                    down: false,
                },
            );
        }
    }

    pub(super) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = button_bit(event.button) else {
            return;
        };
        let Some(position) = self
            .viewport
            .get()
            .and_then(|view| view.position(event.position, false))
        else {
            return;
        };
        self.focus(window, cx);
        self.sync_modifiers(event.modifiers, cx);
        if self.input.is_some() {
            self.controls.buttons |= button;
            self.controls.position = position;
            self.send_control(pointer(self.controls.buttons, position), cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = button_bit(event.button) else {
            return;
        };
        if self.controls.buttons & button == 0 {
            return;
        }
        let position = self
            .viewport
            .get()
            .and_then(|view| view.position(event.position, true))
            .unwrap_or(self.controls.position);
        self.controls.buttons &= !button;
        self.controls.position = position;
        self.send_control(pointer(self.controls.buttons, position), cx);
        cx.stop_propagation();
    }

    pub(super) fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Context<Self>) {
        let position = self
            .viewport
            .get()
            .and_then(|view| view.position(event.position, self.controls.dragging()));
        if let Some(position) = position {
            self.controls.position = position;
            self.send_motion(pointer(self.controls.buttons, position));
        }
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self
            .viewport
            .get()
            .and_then(|view| view.position(event.position, false))
        else {
            return;
        };
        let steps = match event.delta {
            ScrollDelta::Lines(delta) => point(notch(delta.x), notch(delta.y)),
            ScrollDelta::Pixels(delta) => point(
                trackpad_steps(&mut self.controls.scroll.x, delta.x),
                trackpad_steps(&mut self.controls.scroll.y, delta.y),
            ),
        };
        self.controls.position = position;
        let held = self.controls.buttons;
        for (count, positive, negative) in [
            (steps.y, WHEEL_UP, WHEEL_DOWN),
            (steps.x, WHEEL_LEFT, WHEEL_RIGHT),
        ] {
            let wheel = if count > 0 { positive } else { negative };
            for _ in 0..count.unsigned_abs() {
                self.send_pulse(pointer(held | wheel, position), pointer(held, position));
            }
        }
        cx.stop_propagation();
    }
}

fn clipboard_text(item: ClipboardItem) -> Option<String> {
    // ClipboardItem::text also converts copied files to their local path names.
    item.into_entries().find_map(|entry| match entry {
        ClipboardEntry::String(value) if !value.text.is_empty() && !value.text.contains('\0') => {
            Some(value.into_text())
        }
        _ => None,
    })
}

fn is_paste(key: &str, modifiers: Modifiers) -> bool {
    !modifiers.alt
        && match key {
            "v" => {
                (modifiers.control && !modifiers.platform)
                    || (cfg!(target_os = "macos") && modifiers.platform && !modifiers.control)
            }
            "insert" => modifiers.shift && !modifiers.control && !modifiers.platform,
            _ => false,
        }
}

fn pointer(buttons: u8, (x, y): (u16, u16)) -> Input {
    Input::Pointer { buttons, x, y }
}

fn button_bit(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(1 << 0),
        MouseButton::Middle => Some(1 << 1),
        MouseButton::Right => Some(1 << 2),
        MouseButton::Navigate(_) => None,
    }
}

fn trackpad_steps(remainder: &mut f32, delta: Pixels) -> i8 {
    const PIXELS_PER_STEP: f32 = 24.;
    let distance = *remainder + f32::from(delta);
    *remainder = distance % PIXELS_PER_STEP;
    (distance / PIXELS_PER_STEP).clamp(-8., 8.) as i8
}

fn notch(delta: f32) -> i8 {
    i8::from(delta > 0.) - i8::from(delta < 0.)
}

#[cfg(windows)]
fn shifted_alias(key: &str) -> Option<&'static str> {
    // Windows GPUI names can change with Shift. Recover the matching release on a US layout.
    const KEY_PAIRS: [(&str, &str); 21] = [
        ("1", "!"),
        ("2", "@"),
        ("3", "#"),
        ("4", "$"),
        ("5", "%"),
        ("6", "^"),
        ("7", "&"),
        ("8", "*"),
        ("9", "("),
        ("0", ")"),
        ("`", "~"),
        ("-", "_"),
        ("=", "+"),
        ("[", "{"),
        ("]", "}"),
        ("\\", "|"),
        (";", ":"),
        ("'", "\""),
        (",", "<"),
        (".", ">"),
        ("/", "?"),
    ];
    KEY_PAIRS.iter().find_map(|&(base, shifted)| {
        if key == base {
            Some(shifted)
        } else if key == shifted {
            Some(base)
        } else {
            None
        }
    })
}

#[cfg(not(windows))]
fn shifted_alias(_: &str) -> Option<&'static str> {
    None
}

fn keysym(key: &Keystroke) -> Option<u32> {
    // RFB key events use X11 keysyms, including the Unicode keysym range.
    let named = match key.key.as_str() {
        "backspace" => Some(0xff08),
        "tab" | "iso_left_tab" => Some(0xff09),
        "enter" | "return" => Some(0xff0d),
        "pause" => Some(0xff13),
        "scrolllock" | "scroll_lock" => Some(0xff14),
        "escape" => Some(0xff1b),
        "home" => Some(0xff50),
        "left" => Some(0xff51),
        "up" => Some(0xff52),
        "right" => Some(0xff53),
        "down" => Some(0xff54),
        "pageup" => Some(0xff55),
        "pagedown" => Some(0xff56),
        "end" => Some(0xff57),
        "print" | "printscreen" => Some(0xff61),
        "insert" => Some(0xff63),
        "menu" => Some(0xff67),
        "numlock" | "num_lock" => Some(0xff7f),
        "delete" => Some(0xffff),
        "space" => Some(0x20),
        other => other
            .strip_prefix('f')
            .and_then(|number| number.parse::<u32>().ok())
            .filter(|number| (1..=35).contains(number))
            .map(|number| 0xffbd + number),
    };
    named.or_else(|| {
        let character = key
            .key_char
            .as_deref()
            .and_then(printable)
            .or_else(|| printable(&key.key))?;
        let code = u32::from(character);
        Some(if code <= 0xff {
            code
        } else {
            0x0100_0000 | code
        })
    })
}

fn printable(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars
        .next()
        .filter(|character| !character.is_control() && chars.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::{
        ClipboardEntry, ClipboardItem, ExternalPaths, Keystroke, Modifiers, clipboard_text,
        is_paste, keysym,
    };

    #[test]
    fn clipboard_shares_only_plain_text() {
        let files = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec!["private.txt".into()].into(),
            ))],
        };
        assert_eq!(clipboard_text(files), None);
        assert_eq!(
            clipboard_text(ClipboardItem::new_string("a\0b".into())),
            None
        );
        assert_eq!(
            clipboard_text(ClipboardItem::new_string("文字".into())),
            Some("文字".into())
        );
    }

    #[test]
    fn clipboard_is_only_sent_for_paste_shortcuts() {
        assert!(is_paste("v", Modifiers::control()));
        assert!(is_paste("v", Modifiers::control_shift()));
        assert!(is_paste("insert", Modifiers::shift()));
        assert!(!is_paste("c", Modifiers::control()));
        assert!(!is_paste("v", Modifiers::default()));
        assert!(!is_paste("v", Modifiers::control() | Modifiers::alt()));
        assert!(!is_paste("insert", Modifiers::control()));
    }

    #[test]
    fn keysyms_cover_navigation_shifted_characters_and_unicode() {
        let key = |name: &str, character: Option<&str>| Keystroke {
            key: name.into(),
            key_char: character.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(keysym(&key("f12", None)), Some(0xffc9));
        assert_eq!(keysym(&key("left", None)), Some(0xff51));
        assert_eq!(keysym(&key("a", Some("A"))), Some(0x41));
        assert_eq!(keysym(&key("e", Some("é"))), Some(0xe9));
        assert_eq!(keysym(&key("e", Some("你"))), Some(0x0100_4f60));
        assert_eq!(keysym(&key("c", Some("\u{3}"))), Some(0x63));
        assert_eq!(keysym(&key("unknown", None)), None);
    }
}
