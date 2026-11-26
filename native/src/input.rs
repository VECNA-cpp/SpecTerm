//! Native Win32 Keyboard & Mouse VT/xterm/CSI-u Encoder.
//!
//! Preserves 100% of SpecTerm's power-user input behavior:
//! - Full xterm / VT / Application Cursor (`DECCKM`) arrows, Home/End, Ins/Del, PgUp/PgDn, F1..F12
//! - Modifier parameter encoding (`;2` Shift, `;3` Alt, `;5` Ctrl, `;6` Ctrl+Shift, etc.)
//! - Extended `CSI u` chords (`Shift+Enter`, `Ctrl+Enter`, `Ctrl+Shift+Enter`, plus
//!   `Ctrl+;`, `Ctrl+,`, `Ctrl+.`, `Ctrl+'` inside alternate-screen TUIs like Neovim/tmux)
//! - Smart `Ctrl+C` (copies selection when active, otherwise sends `\x03` SIGINT)
//! - Smart `Ctrl+V` (pastes clipboard outside alt-screen; passes raw `\x16` inside Vim/alt-screen!)
//! - Bracketed paste (`\x1b[200~...\x1b[201~`) when `TermMode::BRACKETED_PASTE` is active
//! - SGR 1006 & X10 mouse event encoding for TUI apps (with `Shift` bypass to force text selection)

use alacritty_terminal::term::TermMode;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Debug, Clone, Copy, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Modifiers {
    pub fn from_os() -> Self {
        unsafe {
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
            Self { ctrl, shift, alt }
        }
    }

    /// Standard xterm modifier code: 1 + shift(1) + alt(2) + ctrl(4). Returns 1 if none.
    pub fn xterm_param(self) -> u8 {
        let mut m = 1u8;
        if self.shift {
            m += 1;
        }
        if self.alt {
            m += 2;
        }
        if self.ctrl {
            m += 4;
        }
        m
    }

    #[allow(dead_code)]
    pub fn any(self) -> bool {
        self.ctrl || self.shift || self.alt
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppShortcut {
    NewTab,
    ClosePaneOrTab,
    SplitVertical,
    SplitHorizontal,
    FocusNeighbor(i32, i32),
    NextTab,
    PrevTab,
    SwitchTab(usize),
    ToggleSearch,
    ToggleProfileMenu,
    Copy,
    Paste,
    SmartCtrlC,
    SmartCtrlV,
    FontZoomIn,
    FontZoomOut,
    FontZoomReset,
    OpacityUp,
    OpacityDown,
    ScrollPageUp,
    ScrollPageDown,
    ScrollTop,
    ScrollBottom,
}

/// Check if a keydown corresponds to a SpecTerm app-level shortcut.
pub fn match_shortcut(vk: u16, mods: Modifiers) -> Option<AppShortcut> {
    // Ctrl + Shift shortcuts
    if mods.ctrl && mods.shift && !mods.alt {
        match vk {
            0x54 => return Some(AppShortcut::NewTab),          // T
            0x57 => return Some(AppShortcut::ClosePaneOrTab),  // W
            0x46 => return Some(AppShortcut::ToggleSearch),    // F
            0x50 => return Some(AppShortcut::ToggleProfileMenu), // P
            0x43 => return Some(AppShortcut::Copy),            // C
            0x56 => return Some(AppShortcut::Paste),           // V
            0x44 => return Some(AppShortcut::SplitVertical),   // D
            0x45 => return Some(AppShortcut::SplitHorizontal), // E
            0x09 => return Some(AppShortcut::PrevTab),         // Tab
            _ => {}
        }
    }

    // Alt + Shift split shortcuts (Windows Terminal muscle memory)
    if mods.alt && mods.shift && !mods.ctrl {
        match vk {
            0x44 => return Some(AppShortcut::SplitVertical),   // D
            0xBD | 0x6D => return Some(AppShortcut::SplitHorizontal), // - / _
            _ => {}
        }
    }

    // Alt + Arrow spatial pane navigation
    if mods.alt && !mods.ctrl && !mods.shift {
        match vk {
            x if x == VK_LEFT.0 => return Some(AppShortcut::FocusNeighbor(-1, 0)),
            x if x == VK_RIGHT.0 => return Some(AppShortcut::FocusNeighbor(1, 0)),
            x if x == VK_UP.0 => return Some(AppShortcut::FocusNeighbor(0, -1)),
            x if x == VK_DOWN.0 => return Some(AppShortcut::FocusNeighbor(0, 1)),
            _ => {}
        }
    }

    // Ctrl + Alt + Up/Down glass opacity tuning
    if mods.ctrl && mods.alt && !mods.shift {
        if vk == VK_UP.0 {
            return Some(AppShortcut::OpacityUp);
        }
        if vk == VK_DOWN.0 {
            return Some(AppShortcut::OpacityDown);
        }
    }

    // Ctrl-only shortcuts
    if mods.ctrl && !mods.shift && !mods.alt {
        match vk {
            0x43 => return Some(AppShortcut::SmartCtrlC), // C
            0x56 => return Some(AppShortcut::SmartCtrlV), // V
            0x09 => return Some(AppShortcut::NextTab),    // Tab
            0xBB | 0x6B => return Some(AppShortcut::FontZoomIn),  // =/+
            0xBD | 0x6D => return Some(AppShortcut::FontZoomOut), // -/_
            0x30 | 0x60 => return Some(AppShortcut::FontZoomReset), // 0
            x if x == VK_INSERT.0 => return Some(AppShortcut::Copy),
            0x31..=0x39 => return Some(AppShortcut::SwitchTab((vk - 0x31) as usize)),
            _ => {}
        }
    }

    // Shift-only shortcuts (scrollback navigation + Shift+Insert paste)
    if mods.shift && !mods.ctrl && !mods.alt {
        if vk == VK_INSERT.0 {
            return Some(AppShortcut::Paste);
        }
        if vk == VK_PRIOR.0 {
            return Some(AppShortcut::ScrollPageUp);
        }
        if vk == VK_NEXT.0 {
            return Some(AppShortcut::ScrollPageDown);
        }
        if vk == VK_HOME.0 {
            return Some(AppShortcut::ScrollTop);
        }
        if vk == VK_END.0 {
            return Some(AppShortcut::ScrollBottom);
        }
    }

    None
}

/// Encode special keys (`WM_KEYDOWN` / `WM_SYSKEYDOWN`) into VT / xterm / CSI u byte sequences.
/// Returns `Some(bytes)` if handled by keydown (suppressing subsequent `WM_CHAR`), or `None`
/// if the key should flow to `WM_CHAR` for normal text input.
pub fn encode_keydown(vk: u16, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);
    let m = mods.xterm_param();

    // Extended CSI u Enter chords (Shift+Enter, Ctrl+Enter, Ctrl+Shift+Enter)
    if vk == VK_RETURN.0 {
        if mods.ctrl && mods.shift && !mods.alt {
            return Some(b"\x1b[13;6u".to_vec());
        }
        if mods.ctrl && !mods.shift && !mods.alt {
            return Some(b"\x1b[13;5u".to_vec());
        }
        if mods.shift && !mods.ctrl && !mods.alt {
            return Some(b"\x1b[13;2u".to_vec());
        }
        if mods.alt && !mods.ctrl {
            return Some(b"\x1b\r".to_vec());
        }
        return Some(b"\r".to_vec());
    }

    // Backspace: Ctrl+Backspace sends \x08 (backward-kill-word in .spectre_rc), plain sends \x7f
    if vk == VK_BACK.0 {
        if mods.ctrl {
            return Some(if mods.alt { b"\x1b\x08".to_vec() } else { b"\x08".to_vec() });
        }
        return Some(if mods.alt { b"\x1b\x7f".to_vec() } else { b"\x7f".to_vec() });
    }

    // Tab / Shift+Tab
    if vk == VK_TAB.0 {
        if mods.shift && !mods.ctrl && !mods.alt {
            return Some(b"\x1b[Z".to_vec());
        }
        if !mods.ctrl && !mods.alt {
            return Some(b"\t".to_vec());
        }
    }

    // Escape
    if vk == VK_ESCAPE.0 {
        return Some(if mods.alt { b"\x1b\x1b".to_vec() } else { b"\x1b".to_vec() });
    }

    // Arrow keys
    let arrow_letter = match vk {
        x if x == VK_UP.0 => Some('A'),
        x if x == VK_DOWN.0 => Some('B'),
        x if x == VK_RIGHT.0 => Some('C'),
        x if x == VK_LEFT.0 => Some('D'),
        _ => None,
    };
    if let Some(ch) = arrow_letter {
        return Some(if m > 1 {
            format!("\x1b[1;{m}{ch}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{ch}").into_bytes()
        } else {
            format!("\x1b[{ch}").into_bytes()
        });
    }

    // Home / End
    if vk == VK_HOME.0 || vk == VK_END.0 {
        let ch = if vk == VK_HOME.0 { 'H' } else { 'F' };
        return Some(if m > 1 {
            format!("\x1b[1;{m}{ch}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{ch}").into_bytes()
        } else {
            format!("\x1b[{ch}").into_bytes()
        });
    }

    // Insert / Delete / PageUp / PageDown
    let tilde_code = match vk {
        x if x == VK_INSERT.0 => Some(2),
        x if x == VK_DELETE.0 => Some(3),
        x if x == VK_PRIOR.0 => Some(5),
        x if x == VK_NEXT.0 => Some(6),
        _ => None,
    };
    if let Some(code) = tilde_code {
        return Some(if m > 1 {
            format!("\x1b[{code};{m}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        });
    }

    // Function keys F1..F12
    match vk {
        x if x == VK_F1.0 => return Some(encode_f1_4('P', m)),
        x if x == VK_F2.0 => return Some(encode_f1_4('Q', m)),
        x if x == VK_F3.0 => return Some(encode_f1_4('R', m)),
        x if x == VK_F4.0 => return Some(encode_f1_4('S', m)),
        x if x == VK_F5.0 => return Some(encode_tilde_fn(15, m)),
        x if x == VK_F6.0 => return Some(encode_tilde_fn(17, m)),
        x if x == VK_F7.0 => return Some(encode_tilde_fn(18, m)),
        x if x == VK_F8.0 => return Some(encode_tilde_fn(19, m)),
        x if x == VK_F9.0 => return Some(encode_tilde_fn(20, m)),
        x if x == VK_F10.0 => return Some(encode_tilde_fn(21, m)),
        x if x == VK_F11.0 => return Some(encode_tilde_fn(23, m)),
        x if x == VK_F12.0 => return Some(encode_tilde_fn(24, m)),
        _ => {}
    }

    // Extended CSI u punctuation chords inside alternate-screen TUIs (Neovim, tmux, helix)
    if alt_screen && mods.ctrl && !mods.alt {
        let cp = match vk {
            0xBA => Some(59), // ;
            0xBC => Some(44), // ,
            0xBE => Some(46), // .
            0xDE => Some(39), // '
            _ => None,
        };
        if let Some(codepoint) = cp {
            return Some(format!("\x1b[{codepoint};{m}u").into_bytes());
        }
    }

    // Ctrl + Space -> NUL (\x00)
    if mods.ctrl && !mods.alt && vk == VK_SPACE.0 {
        return Some(vec![0x00]);
    }

    // Ctrl + A..Z (when not AltGr)
    if mods.ctrl && !mods.alt && (0x41..=0x5A).contains(&vk) {
        let ctrl_byte = (vk - 0x40) as u8;
        return Some(vec![ctrl_byte]);
    }

    // Ctrl + [ \ ] ^ _ /
    if mods.ctrl && !mods.alt {
        match vk {
            0xDB => return Some(vec![0x1B]), // Ctrl+[
            0xDC => return Some(vec![0x1C]), // Ctrl+\
            0xDD => return Some(vec![0x1D]), // Ctrl+]
            0x36 if mods.shift => return Some(vec![0x1E]), // Ctrl+^
            0xBD if mods.shift => return Some(vec![0x1F]), // Ctrl+_
            0xBF => return Some(vec![0x1F]), // Ctrl+/
            _ => {}
        }
    }

    // Alt + A..Z / 0..9 -> ESC + char (bash readline Alt+B, Alt+F, Alt+D, Alt+.)
    if mods.alt && !mods.ctrl {
        if (0x41..=0x5A).contains(&vk) {
            let ch = if mods.shift {
                vk as u8
            } else {
                (vk as u8) + 32
            };
            return Some(vec![0x1B, ch]);
        }
        if (0x30..=0x39).contains(&vk) {
            return Some(vec![0x1B, vk as u8]);
        }
        match vk {
            0xBE => return Some(vec![0x1B, b'.']),
            0xBC => return Some(vec![0x1B, b',']),
            0xBF => return Some(vec![0x1B, b'/']),
            0xBA => return Some(vec![0x1B, b';']),
            0xDB => return Some(vec![0x1B, b'[']),
            0xDD => return Some(vec![0x1B, b']']),
            _ => {}
        }
    }

    None
}

fn encode_f1_4(ch: char, m: u8) -> Vec<u8> {
    if m > 1 {
        format!("\x1b[1;{m}{ch}").into_bytes()
    } else {
        format!("\x1bO{ch}").into_bytes()
    }
}

fn encode_tilde_fn(code: u8, m: u8) -> Vec<u8> {
    if m > 1 {
        format!("\x1b[{code};{m}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

/// Format clipboard text for PTY paste (handles CRLF -> CR normalization and bracketed paste).
pub fn format_paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = Vec::with_capacity(normalized.len() + 16);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

/// Encode terminal mouse event (button: 0=left, 1=mid, 2=right, 64=wheelUp, 65=wheelDown).
pub fn encode_mouse_event(
    button: u8,
    col: usize,
    row: usize,
    pressed: bool,
    mods: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let mut cb = button;
    if mods.shift {
        cb |= 4;
    }
    if mods.alt {
        cb |= 8;
    }
    if mods.ctrl {
        cb |= 16;
    }
    let cx = col + 1;
    let cy = row + 1;

    if mode.contains(TermMode::SGR_MOUSE) {
        let suffix = if pressed { 'M' } else { 'm' };
        Some(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes())
    } else {
        let b = if pressed { cb } else { 3 };
        let x = (cx.min(223) as u8).saturating_add(32);
        let y = (cy.min(223) as u8).saturating_add(32);
        Some(vec![0x1B, b'[', b'M', b.saturating_add(32), x, y])
    }
}
