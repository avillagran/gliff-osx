//! Mapping between Linux evdev keycodes/mouse buttons (sent by the Gliff
//! client) and macOS Quartz / Carbon virtual key codes (`CGKeyCode` / `kVK_*`).

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// macOS `CGEventFlags` bitmask constants (`<CoreGraphics/CGEventTypes.h>`).
pub const FLAG_ALPHA_SHIFT: u64 = 0x0001_0000; // Caps Lock
pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_ALTERNATE: u64 = 0x0008_0000; // Option / Alt
pub const FLAG_COMMAND: u64 = 0x0010_0000; // Command / Super / Meta

/// Mouse button decoded from Linux evdev `BTN_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl MouseButton {
    /// macOS `CGMouseButton` integer ID (0=Left, 1=Right, 2=Center, 3=X1, 4=X2).
    pub fn cg_id(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Middle => 2,
            Self::X1 => 3,
            Self::X2 => 4,
        }
    }

    pub fn bit(self) -> u8 {
        1u8 << self.cg_id()
    }
}

/// Convert a Linux evdev `BTN_*` code into a [`MouseButton`].
pub fn evdev_to_mouse_button(button: u32) -> Option<MouseButton> {
    match button {
        0x110 => Some(MouseButton::Left),   // BTN_LEFT
        0x111 => Some(MouseButton::Right),  // BTN_RIGHT
        0x112 => Some(MouseButton::Middle), // BTN_MIDDLE
        0x113 => Some(MouseButton::X1),     // BTN_SIDE (Back)
        0x114 => Some(MouseButton::X2),     // BTN_EXTRA (Forward)
        _ => None,
    }
}

/// Return the macOS `CGEventFlags` bit associated with an evdev modifier keycode.
pub fn evdev_modifier_flag(keycode: u32) -> Option<u64> {
    match keycode {
        42 | 54 => Some(FLAG_SHIFT),      // KEY_LEFTSHIFT, KEY_RIGHTSHIFT
        29 | 97 => Some(FLAG_CONTROL),    // KEY_LEFTCTRL, KEY_RIGHTCTRL
        56 | 100 => Some(FLAG_ALTERNATE), // KEY_LEFTALT, KEY_RIGHTALT
        125 | 126 => Some(FLAG_COMMAND),  // KEY_LEFTMETA, KEY_RIGHTMETA
        58 => Some(FLAG_ALPHA_SHIFT),     // KEY_CAPSLOCK
        _ => None,
    }
}

/// Convert a Linux evdev keycode (`KEY_*` from `<linux/input-event-codes.h>`)
/// to a macOS Carbon/Quartz `CGKeyCode` (`kVK_*` from `<HIToolbox/Events.h>`).
pub fn evdev_to_mac_keycode(keycode: u32) -> Option<u16> {
    Some(match keycode {
        // Row 0: Escape & number row
        1 => 0x35,  // KEY_ESC -> kVK_Escape
        2 => 0x12,  // KEY_1 -> kVK_ANSI_1
        3 => 0x13,  // KEY_2 -> kVK_ANSI_2
        4 => 0x14,  // KEY_3 -> kVK_ANSI_3
        5 => 0x15,  // KEY_4 -> kVK_ANSI_4
        6 => 0x17,  // KEY_5 -> kVK_ANSI_5
        7 => 0x16,  // KEY_6 -> kVK_ANSI_6
        8 => 0x1A,  // KEY_7 -> kVK_ANSI_7
        9 => 0x1C,  // KEY_8 -> kVK_ANSI_8
        10 => 0x19, // KEY_9 -> kVK_ANSI_9
        11 => 0x1D, // KEY_0 -> kVK_ANSI_0
        12 => 0x1B, // KEY_MINUS -> kVK_ANSI_Minus
        13 => 0x18, // KEY_EQUAL -> kVK_ANSI_Equal
        14 => 0x33, // KEY_BACKSPACE -> kVK_Delete

        // Row 1: Tab & QWERTY
        15 => 0x30, // KEY_TAB -> kVK_Tab
        16 => 0x0C, // KEY_Q -> kVK_ANSI_Q
        17 => 0x0D, // KEY_W -> kVK_ANSI_W
        18 => 0x0E, // KEY_E -> kVK_ANSI_E
        19 => 0x0F, // KEY_R -> kVK_ANSI_R
        20 => 0x11, // KEY_T -> kVK_ANSI_T
        21 => 0x10, // KEY_Y -> kVK_ANSI_Y
        22 => 0x20, // KEY_U -> kVK_ANSI_U
        23 => 0x22, // KEY_I -> kVK_ANSI_I
        24 => 0x1F, // KEY_O -> kVK_ANSI_O
        25 => 0x23, // KEY_P -> kVK_ANSI_P
        26 => 0x21, // KEY_LEFTBRACE -> kVK_ANSI_LeftBracket
        27 => 0x1E, // KEY_RIGHTBRACE -> kVK_ANSI_RightBracket
        28 => 0x24, // KEY_ENTER -> kVK_Return

        // Row 2: Ctrl & ASDF
        29 => 0x3B, // KEY_LEFTCTRL -> kVK_Control
        30 => 0x00, // KEY_A -> kVK_ANSI_A
        31 => 0x01, // KEY_S -> kVK_ANSI_S
        32 => 0x02, // KEY_D -> kVK_ANSI_D
        33 => 0x03, // KEY_F -> kVK_ANSI_F
        34 => 0x05, // KEY_G -> kVK_ANSI_G
        35 => 0x04, // KEY_H -> kVK_ANSI_H
        36 => 0x26, // KEY_J -> kVK_ANSI_J
        37 => 0x28, // KEY_K -> kVK_ANSI_K
        38 => 0x25, // KEY_L -> kVK_ANSI_L
        39 => 0x29, // KEY_SEMICOLON -> kVK_ANSI_Semicolon
        40 => 0x27, // KEY_APOSTROPHE -> kVK_ANSI_Quote
        41 => 0x32, // KEY_GRAVE -> kVK_ANSI_Grave

        // Row 3: Shift & ZXCV
        42 => 0x38, // KEY_LEFTSHIFT -> kVK_Shift
        43 => 0x2A, // KEY_BACKSLASH -> kVK_ANSI_Backslash
        44 => 0x06, // KEY_Z -> kVK_ANSI_Z
        45 => 0x07, // KEY_X -> kVK_ANSI_X
        46 => 0x08, // KEY_C -> kVK_ANSI_C
        47 => 0x09, // KEY_V -> kVK_ANSI_V
        48 => 0x0B, // KEY_B -> kVK_ANSI_B
        49 => 0x2D, // KEY_N -> kVK_ANSI_N
        50 => 0x2E, // KEY_M -> kVK_ANSI_M
        51 => 0x2B, // KEY_COMMA -> kVK_ANSI_Comma
        52 => 0x2F, // KEY_DOT -> kVK_ANSI_Period
        53 => 0x2C, // KEY_SLASH -> kVK_ANSI_Slash
        54 => 0x3C, // KEY_RIGHTSHIFT -> kVK_RightShift

        // Keypad multiply, Alt, Space, CapsLock
        55 => 0x43, // KEY_KPASTERISK -> kVK_ANSI_KeypadMultiply
        56 => 0x3A, // KEY_LEFTALT -> kVK_Option
        57 => 0x31, // KEY_SPACE -> kVK_Space
        58 => 0x39, // KEY_CAPSLOCK -> kVK_CapsLock

        // Function keys F1..F10
        59 => 0x7A, // KEY_F1 -> kVK_F1
        60 => 0x78, // KEY_F2 -> kVK_F2
        61 => 0x63, // KEY_F3 -> kVK_F3
        62 => 0x76, // KEY_F4 -> kVK_F4
        63 => 0x60, // KEY_F5 -> kVK_F5
        64 => 0x61, // KEY_F6 -> kVK_F6
        65 => 0x62, // KEY_F7 -> kVK_F7
        66 => 0x64, // KEY_F8 -> kVK_F8
        67 => 0x65, // KEY_F9 -> kVK_F9
        68 => 0x6D, // KEY_F10 -> kVK_F10

        // Numpad
        69 => 0x47, // KEY_NUMLOCK -> kVK_ANSI_KeypadClear
        71 => 0x59, // KEY_KP7
        72 => 0x5B, // KEY_KP8
        73 => 0x5C, // KEY_KP9
        74 => 0x4E, // KEY_KPMINUS
        75 => 0x56, // KEY_KP4
        76 => 0x57, // KEY_KP5
        77 => 0x58, // KEY_KP6
        78 => 0x45, // KEY_KPPLUS
        79 => 0x53, // KEY_KP1
        80 => 0x54, // KEY_KP2
        81 => 0x55, // KEY_KP3
        82 => 0x52, // KEY_KP0
        83 => 0x41, // KEY_KPDOT

        // ISO extra key & F11/F12
        86 => 0x0A, // KEY_102ND -> kVK_ISO_Section
        87 => 0x67, // KEY_F11 -> kVK_F11
        88 => 0x6F, // KEY_F12 -> kVK_F12

        // JIS keys
        89 => 0x5E, // KEY_RO -> kVK_JIS_Underscore
        92 => 0x68, // KEY_HENKAN -> kVK_JIS_Kana
        94 => 0x66, // KEY_MUHENKAN -> kVK_JIS_Eisu

        // Extended keys & right modifiers
        96 => 0x4C,  // KEY_KPENTER -> kVK_ANSI_KeypadEnter
        97 => 0x3E,  // KEY_RIGHTCTRL -> kVK_RightControl
        98 => 0x4B,  // KEY_KPSLASH -> kVK_ANSI_KeypadDivide
        100 => 0x3D, // KEY_RIGHTALT -> kVK_RightOption
        102 => 0x73, // KEY_HOME -> kVK_Home
        103 => 0x7E, // KEY_UP -> kVK_UpArrow
        104 => 0x74, // KEY_PAGEUP -> kVK_PageUp
        105 => 0x7B, // KEY_LEFT -> kVK_LeftArrow
        106 => 0x7C, // KEY_RIGHT -> kVK_RightArrow
        107 => 0x77, // KEY_END -> kVK_End
        108 => 0x7D, // KEY_DOWN -> kVK_DownArrow
        109 => 0x79, // KEY_PAGEDOWN -> kVK_PageDown
        110 => 0x72, // KEY_INSERT -> kVK_Help
        111 => 0x75, // KEY_DELETE -> kVK_ForwardDelete

        // Volume & keypad extras
        113 => 0x4A, // KEY_MUTE -> kVK_Mute
        114 => 0x49, // KEY_VOLUMEDOWN -> kVK_VolumeDown
        115 => 0x48, // KEY_VOLUMEUP -> kVK_VolumeUp
        117 => 0x51, // KEY_KPEQUAL -> kVK_ANSI_KeypadEquals
        121 => 0x5F, // KEY_KPCOMMA -> kVK_JIS_KeypadComma
        124 => 0x5D, // KEY_YEN -> kVK_JIS_Yen

        // Command / Super keys
        125 => 0x37, // KEY_LEFTMETA -> kVK_Command
        126 => 0x36, // KEY_RIGHTMETA -> kVK_RightCommand

        // F13..F20
        183 => 0x69, // KEY_F13
        184 => 0x6B, // KEY_F14
        185 => 0x71, // KEY_F15
        186 => 0x6A, // KEY_F16
        187 => 0x40, // KEY_F17
        188 => 0x4F, // KEY_F18
        189 => 0x50, // KEY_F19
        190 => 0x5A, // KEY_F20

        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_mac_keys_and_modifiers() {
        assert_eq!(evdev_to_mac_keycode(1), Some(0x35)); // ESC
        assert_eq!(evdev_to_mac_keycode(30), Some(0x00)); // A
        assert_eq!(evdev_to_mac_keycode(46), Some(0x08)); // C
        assert_eq!(evdev_to_mac_keycode(47), Some(0x09)); // V
        assert_eq!(evdev_to_mac_keycode(28), Some(0x24)); // Return
        assert_eq!(evdev_to_mac_keycode(14), Some(0x33)); // Backspace
        assert_eq!(evdev_to_mac_keycode(111), Some(0x75)); // ForwardDelete
        assert_eq!(evdev_to_mac_keycode(125), Some(0x37)); // Left Command
        assert_eq!(evdev_to_mac_keycode(126), Some(0x36)); // Right Command
        assert_eq!(evdev_to_mac_keycode(29), Some(0x3B)); // Left Control
        assert_eq!(evdev_to_mac_keycode(56), Some(0x3A)); // Left Option
        assert_eq!(evdev_to_mac_keycode(103), Some(0x7E)); // Up Arrow
        assert_eq!(evdev_to_mac_keycode(86), Some(0x0A)); // ISO section
        assert_eq!(evdev_to_mac_keycode(9999), None);
    }

    #[test]
    fn maps_modifier_flags_and_mouse_buttons() {
        assert_eq!(evdev_modifier_flag(125), Some(FLAG_COMMAND));
        assert_eq!(evdev_modifier_flag(29), Some(FLAG_CONTROL));
        assert_eq!(evdev_modifier_flag(56), Some(FLAG_ALTERNATE));
        assert_eq!(evdev_modifier_flag(42), Some(FLAG_SHIFT));
        assert_eq!(evdev_modifier_flag(30), None);

        assert_eq!(evdev_to_mouse_button(0x110), Some(MouseButton::Left));
        assert_eq!(evdev_to_mouse_button(0x111), Some(MouseButton::Right));
        assert_eq!(evdev_to_mouse_button(0x112), Some(MouseButton::Middle));
        assert_eq!(evdev_to_mouse_button(0x113), Some(MouseButton::X1));
        assert_eq!(evdev_to_mouse_button(0x114), Some(MouseButton::X2));
        assert_eq!(evdev_to_mouse_button(0), None);
    }
}
