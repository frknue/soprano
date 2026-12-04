//! The chat's ⌘ chords across platforms: ⌘ on macOS, Ctrl+Shift on Linux and Windows
//! (`soprano_keys::Platform::binding_modifiers`), with their legends.

use gpui::Modifiers;
use soprano_keys::Platform;
use soprano_ui::keycaps::{KeyPlatform, chord_cap};

/// The physical modifiers of a binding's ⌘ (with optional Shift) on this platform.
fn command_modifiers(shift: bool) -> soprano_keys::Modifiers {
    Platform::current().binding_modifiers(false, true, shift)
}

/// Whether `modifiers` are exactly ⌘ (Ctrl+Shift off the Mac).
pub fn is_command(modifiers: &Modifiers) -> bool {
    let wanted = command_modifiers(false);
    modifiers.control == wanted.ctrl
        && modifiers.alt == wanted.alt
        && modifiers.shift == wanted.shift
        && modifiers.platform == wanted.cmd
}

/// Whether `modifiers` are exactly ⇧⌘ (Ctrl+Shift+Alt off the Mac).
pub fn is_command_shift(modifiers: &Modifiers) -> bool {
    let wanted = command_modifiers(true);
    modifiers.control == wanted.ctrl
        && modifiers.alt == wanted.alt
        && modifiers.shift == wanted.shift
        && modifiers.platform == wanted.cmd
}

/// Whether ⌘ is held, whatever else is (the composer's alternate send while the button shows).
pub fn holds_command(modifiers: &Modifiers) -> bool {
    let wanted = command_modifiers(false);
    (!wanted.cmd || modifiers.platform)
        && (!wanted.ctrl || modifiers.control)
        && (!wanted.shift || modifiers.shift)
}

/// Plain typing: no modifier but Shift.
pub fn is_plain(modifiers: &Modifiers) -> bool {
    !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function
}

/// "⌘-click" (Ctrl+Shift-click).
pub fn command_click() -> String {
    match KeyPlatform::current() {
        KeyPlatform::Mac => "⌘-click".into(),
        KeyPlatform::Other => "Ctrl+Shift-click".into(),
    }
}

/// "⌘↩" (Ctrl+Shift+Enter).
pub fn command_return() -> String {
    match KeyPlatform::current() {
        KeyPlatform::Mac => "⌘↩".into(),
        KeyPlatform::Other => chord_cap(false, true, false, "enter", KeyPlatform::Other),
    }
}

/// The Return key in a tooltip: "↵" (Enter).
pub fn enter() -> String {
    enter_for(KeyPlatform::current())
}

pub fn enter_for(platform: KeyPlatform) -> String {
    chord_cap(false, false, false, "enter", platform)
}

/// Shift-Return in a tooltip: "⇧↵" (Shift+Enter).
pub fn shift_enter() -> String {
    shift_enter_for(KeyPlatform::current())
}

pub fn shift_enter_for(platform: KeyPlatform) -> String {
    chord_cap(false, false, true, "enter", platform)
}

/// The Return key named in a sentence ("Press Return to …"): the Mac's keyboards say Return,
/// the others' Enter.
pub fn return_word() -> &'static str {
    return_word_for(KeyPlatform::current())
}

pub fn return_word_for(platform: KeyPlatform) -> &'static str {
    match platform {
        KeyPlatform::Mac => "Return",
        KeyPlatform::Other => "Enter",
    }
}

/// "⌘1" … "⌘9" in the model picker.
pub fn command_digit(digit: usize) -> String {
    chord_cap(false, true, false, &digit.to_string(), KeyPlatform::current())
}

/// "⌃C" (Ctrl+C) in the return-to-terminal hint.
pub fn ctrl_c() -> String {
    ctrl_c_for(KeyPlatform::current())
}

pub fn ctrl_c_for(platform: KeyPlatform) -> String {
    chord_cap(true, false, false, "c", platform)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_key_legends_use_enter_and_shift_enter_off_the_mac() {
        assert_eq!(enter_for(KeyPlatform::Mac), "↵");
        assert_eq!(shift_enter_for(KeyPlatform::Mac), "⇧↵");
        assert_eq!(return_word_for(KeyPlatform::Mac), "Return");
        assert_eq!(ctrl_c_for(KeyPlatform::Mac), "⌃C");
        assert_eq!(enter_for(KeyPlatform::Other), "Enter");
        assert_eq!(shift_enter_for(KeyPlatform::Other), "Shift+Enter");
        assert_eq!(return_word_for(KeyPlatform::Other), "Enter");
        assert_eq!(ctrl_c_for(KeyPlatform::Other), "Ctrl+C");
    }
}
