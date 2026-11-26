//! Native Terminal Pane Session: `alacritty_terminal::Term` + `NativeConPty` +
//! zero-IPC direct VTE parsing on the PTY reader thread.
//!
//! Architecture:
//! - PTY bytes flow straight from `ReadFile` -> `vte::ansi::Processor::advance(&mut term)`
//!   in pure compiled Rust (hundreds of MB/s, zero JS, zero IPC, zero allocations on hot paths).
//! - OpenConsole startup DA1 (`\x1b[c`) is answered in `<0.05ms`.
//! - SpecTerm's ASCII PS1 spine (`\x1b]133;S\x07--`) is translated in-flight into heavy `┗━`
//!   (keeping GNU Readline 8.3 100% flicker-free).
//! - OSC 7 / OSC 9;9 / OSC 133 / OSC 1337;Clear / OSC 0 / OSC 52 / BEL are handled natively.
//! - Posts a single coalesced Win32 wakeup message (`WM_APP_WAKE`) whenever bytes change the grid.

use crate::conpty_backend::{is_openconsole_active, NativeConPty};
use crate::shell;
use crate::smart_resize::{
    self, HeaderRecord, LsBlock, MAX_LS_CAPTURE_BYTES, MAX_TRACKED_HEADERS, MAX_TRACKED_LS_BLOCKS,
};
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor, StdSyncHandler};
use regex::Regex;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const READ_BUF_SIZE: usize = 64 * 1024;
const SPINE_UTF8: &[u8] = "┗━".as_bytes();

#[derive(Clone, Copy)]
pub struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub title: String,
    pub cwd: Option<String>,
    pub prompt_host: String,
    pub is_root: bool,
    pub exited: bool,
    pub has_activity: bool,
    pub command_active: bool,
    pub clear_history_requested: bool,
    pub rows: u16,
    pub cols: u16,
    pub pty_rows: u16,
    pub pty_cols: u16,
    pub primary_smart_cols: u16,
    pub pending_ls_reflow: bool,
    pub ls_blocks: VecDeque<LsBlock>,
    pub headers: VecDeque<HeaderRecord>,
    pub pending_drag_v_pos: Option<usize>,
    pub pending_drag_is_prompt: bool,
    pub last_tui_drag_pty_resize: Option<Instant>,
}

impl Default for SessionMeta {
    fn default() -> Self {
        Self {
            title: "SpecTerm".to_string(),
            cwd: None,
            prompt_host: "VECNA".to_string(),
            is_root: false,
            exited: false,
            has_activity: false,
            command_active: false,
            clear_history_requested: false,
            rows: 26,
            cols: 96,
            pty_rows: 26,
            pty_cols: 96,
            primary_smart_cols: 96,
            pending_ls_reflow: false,
            ls_blocks: VecDeque::new(),
            headers: VecDeque::new(),
            pending_drag_v_pos: None,
            pending_drag_is_prompt: false,
            last_tui_drag_pty_resize: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: Line,
    pub start_col: usize,
    pub end_col: usize, // exclusive
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Url(String),
    File {
        path: String,
        line: Option<u32>,
        col: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredLink {
    pub row: usize, // viewport row
    pub start_col: usize,
    pub end_col: usize, // exclusive
    pub target: LinkTarget,
}

/// Shared wakeup notifier so PTY reader threads post at most 1 queued `WM_APP_WAKE`
/// per UI drain cycle (eliminates message-queue flooding during 1M-line bursts!).
pub struct WakeNotifier {
    hwnd: AtomicUsize,
    pending: AtomicBool,
    wake_msg: u32,
}

#[link(name = "user32")]
extern "system" {
    fn PostMessageW(hwnd: *mut std::ffi::c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

impl WakeNotifier {
    pub fn new(wake_msg: u32) -> Self {
        Self {
            hwnd: AtomicUsize::new(0),
            pending: AtomicBool::new(false),
            wake_msg,
        }
    }

    pub fn set_hwnd(&self, hwnd: isize) {
        self.hwnd.store(hwnd as usize, Ordering::Release);
    }

    pub fn notify(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let raw = self.hwnd.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    PostMessageW(raw as *mut std::ffi::c_void, self.wake_msg, 0, 0);
                }
            }
        }
    }

    pub fn clear_pending(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct SpectreEventProxy {
    pub meta: Arc<Mutex<SessionMeta>>,
    pub pty: Weak<NativeConPty>,
    pub dirty: Arc<AtomicBool>,
    pub wake: Arc<WakeNotifier>,
    pub is_active_tab: Arc<AtomicBool>,
    pub pending_winch_wake: Arc<AtomicBool>,
}

impl EventListener for SpectreEventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(raw_title) => {
                if raw_title == "__CLEAR_TERMINAL__" {
                    if let Ok(mut m) = self.meta.lock() {
                        m.clear_history_requested = true;
                    }
                    self.dirty.store(true, Ordering::Release);
                    self.wake.notify();
                    return;
                }
                if let Ok(mut m) = self.meta.lock() {
                    if let Some(after_root) = raw_title.strip_prefix("ROOTⓈ") {
                        if let Some((_, rest)) = after_root.split_once(':') {
                            m.is_root = true;
                            let path = rest.trim();
                            if !path.is_empty() {
                                m.cwd = Some(path.to_string());
                                m.title = shell::extract_tab_label_from_cwd(path);
                            }
                        }
                    } else if let Some(after_user) = raw_title.strip_prefix("UserⓈ") {
                        if let Some((_, rest)) = after_user.split_once(':') {
                            m.is_root = false;
                            let path = rest.trim();
                            if !path.is_empty() {
                                m.cwd = Some(path.to_string());
                                m.title = shell::extract_tab_label_from_cwd(path);
                            }
                        }
                    } else if !raw_title.trim().is_empty() {
                        let clean = raw_title.trim();
                        // If PowerShell / CMD emits a path as title, show leaf directory name
                        if (clean.len() >= 3 && clean.as_bytes()[1] == b':')
                            || clean.starts_with('/')
                        {
                            m.title = shell::extract_tab_label_from_cwd(clean);
                        } else {
                            m.title = clean.to_string();
                        }
                    }
                }
                self.dirty.store(true, Ordering::Release);
                self.wake.notify();
            }
            Event::ResetTitle => {
                if let Ok(mut m) = self.meta.lock() {
                    m.title = "SpecTerm".to_string();
                }
                self.dirty.store(true, Ordering::Release);
                self.wake.notify();
            }
            Event::PtyWrite(text) => {
                let is_dsr_reply = text.starts_with("\x1b[") && text.ends_with('R');
                if let Some(pty) = self.pty.upgrade() {
                    let _ = pty.write_bytes(text.into_bytes());
                    if is_dsr_reply && self.pending_winch_wake.swap(false, Ordering::AcqRel) {
                        // Wake MSYS2's console reader with 1-byte Ctrl+^ (0x1E, bound to "" in
                        // .spectre_rc) 25ms after DSR so SIGWINCH is delivered immediately and
                        // NEVER swallows the user's first typed keystroke after an idle resize!
                        let wake_pty = Arc::downgrade(&pty);
                        let wake_meta = Arc::clone(&self.meta);
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(25));
                            if let Some(p) = wake_pty.upgrade() {
                                let idle = wake_meta
                                    .lock()
                                    .map(|m| !m.command_active && !m.exited)
                                    .unwrap_or(false);
                                if idle && !p.is_busy() {
                                    let _ = p.write_bytes(vec![0x1E]);
                                }
                            }
                        });
                    }
                }
            }
            Event::ClipboardStore(_, text) => {
                if text.len() <= 2 * 1024 * 1024 {
                    let _ = shell::set_clipboard_text(&text);
                }
            }
            Event::Bell => {
                if !self.is_active_tab.load(Ordering::Acquire) {
                    if let Ok(mut m) = self.meta.lock() {
                        m.has_activity = true;
                    }
                    self.dirty.store(true, Ordering::Release);
                    self.wake.notify();
                }
            }
            Event::Wakeup | Event::CursorBlinkingChange => {
                self.dirty.store(true, Ordering::Release);
                self.wake.notify();
            }
            Event::Exit => {
                if let Ok(mut m) = self.meta.lock() {
                    m.exited = true;
                }
                self.dirty.store(true, Ordering::Release);
                self.wake.notify();
            }
            _ => {}
        }
    }
}

pub struct PaneSession {
    #[allow(dead_code)]
    pub id: u32,
    pub shell: String,
    pub term: Arc<Mutex<Term<SpectreEventProxy>>>,
    pub pty: Arc<NativeConPty>,
    pub meta: Arc<Mutex<SessionMeta>>,
    pub dirty: Arc<AtomicBool>,
    pub is_active_tab: Arc<AtomicBool>,
    pub pending_winch_wake: Arc<AtomicBool>,
    pub last_scroll_at: Option<Instant>,
    pub search_matches: Vec<SearchMatch>,
    pub active_match: Option<usize>,
    pub hovered_link: Option<HoveredLink>,
}

#[inline]
fn may_contain_osc(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    if data[data.len() - 1] == 0x1b {
        return true;
    }
    data.windows(2).any(|w| w == b"\x1b]")
}

/// Single-pass streaming scanner for SpecTerm custom OSC sequences and spine translation:
/// - `OSC 9;9;<cwd>` (Windows Terminal / ConPTY CWD)
/// - `OSC 7;file://...` (POSIX CWD)
/// - `OSC 133;A/B/C/D` (prompt header capture + background tab activity dot)
/// - `OSC 133;S` + `--` -> exact heavy box-drawing `┗━`
/// - `OSC 1337;Clear` (wipe scrollback buffer + tracked resize blocks cleanly)
/// - `OSC 1337;LsStart` .. `OSC 1337;LsEnd` (capture interactive `ls -C` blocks for smart reflow)
fn process_custom_osc_and_spine(
    input: &[u8],
    carry: &mut Vec<u8>,
    ls_capture: &mut Option<Vec<u8>>,
    meta: &Arc<Mutex<SessionMeta>>,
    is_active_tab: &Arc<AtomicBool>,
) -> Vec<u8> {
    let combined: Vec<u8> = if carry.is_empty() {
        input.to_vec()
    } else {
        let mut v = Vec::with_capacity(carry.len() + input.len());
        v.extend_from_slice(carry);
        v.extend_from_slice(input);
        carry.clear();
        v
    };

    let mut out = Vec::with_capacity(combined.len());
    let len = combined.len();
    let mut i = 0usize;

    while i < len {
        if combined[i] == 0x1b {
            if i + 1 == len {
                carry.push(0x1b);
                break;
            }
            if combined[i + 1] == b']' {
                let start = i + 2;
                let mut end = start;
                let mut term_len = 0usize;
                while end < len {
                    if combined[end] == 0x07 {
                        term_len = 1;
                        break;
                    }
                    if combined[end] == 0x1b {
                        if end + 1 == len {
                            // Might be split ST (`\x1b\\`) across chunk boundary
                            break;
                        }
                        if combined[end + 1] == b'\\' {
                            term_len = 2;
                            break;
                        }
                    }
                    if end - start > 512 {
                        break;
                    }
                    end += 1;
                }

                if term_len == 0 {
                    if len - i <= 520 {
                        carry.extend_from_slice(&combined[i..]);
                        break;
                    }
                    // Malformed overly long OSC: emit ESC literally and continue
                    out.push(combined[i]);
                    if let Some(buf) = ls_capture.as_mut() {
                        if buf.len() < MAX_LS_CAPTURE_BYTES {
                            buf.push(combined[i]);
                        } else {
                            *ls_capture = None;
                        }
                    }
                    i += 1;
                    continue;
                }

                let payload = &combined[start..end];
                let after = end + term_len;

                // Spine translation: `\x1b]133;S\x07--` -> `┗━`
                if payload == b"133;S" {
                    if after + 2 > len {
                        carry.extend_from_slice(&combined[i..]);
                        break;
                    }
                    if &combined[after..after + 2] == b"--" {
                        out.extend_from_slice(SPINE_UTF8);
                        i = after + 2;
                        continue;
                    }
                }

                // Smart `ls -C` block capture markers (stripped before VTE)
                if payload == b"1337;LsStart" {
                    *ls_capture = Some(Vec::with_capacity(4096));
                    i = after;
                    continue;
                }
                if payload == b"1337;LsEnd" {
                    if let Some(buf) = ls_capture.take() {
                        if let Some(block) = smart_resize::parse_ls_output(&buf) {
                            if let Ok(mut m) = meta.lock() {
                                let cur_cols = m.cols as usize;
                                let overflows = block
                                    .rendered_lines
                                    .iter()
                                    .any(|l| l.chars().count() > cur_cols);
                                if overflows {
                                    m.pending_ls_reflow = true;
                                }
                                if m.ls_blocks.len() >= MAX_TRACKED_LS_BLOCKS {
                                    m.ls_blocks.pop_front();
                                }
                                m.ls_blocks.push_back(block);
                            }
                        }
                    }
                    i = after;
                    continue;
                }

                handle_osc_payload(payload, meta, is_active_tab);
                out.extend_from_slice(&combined[i..after]);
                i = after;
                continue;
            }
        }

        let b = combined[i];
        out.push(b);
        if let Some(buf) = ls_capture.as_mut() {
            if buf.len() < MAX_LS_CAPTURE_BYTES {
                buf.push(b);
            } else {
                *ls_capture = None;
            }
        }
        i += 1;
    }

    out
}

fn handle_osc_payload(
    payload: &[u8],
    meta: &Arc<Mutex<SessionMeta>>,
    is_active_tab: &Arc<AtomicBool>,
) {
    if let Some(rest) = payload.strip_prefix(b"9;9;") {
        if let Ok(s) = std::str::from_utf8(rest) {
            let clean = s.trim();
            if !clean.is_empty() {
                if let Ok(mut m) = meta.lock() {
                    m.cwd = Some(clean.to_string());
                    m.title = shell::extract_tab_label_from_cwd(clean);
                }
            }
        }
    } else if let Some(rest) = payload.strip_prefix(b"7;") {
        if let Ok(s) = std::str::from_utf8(rest) {
            if let Some(p) = shell::normalize_cwd(s) {
                let p_str = p.to_string_lossy().into_owned();
                if let Ok(mut m) = meta.lock() {
                    m.cwd = Some(p_str.clone());
                    m.title = shell::extract_tab_label_from_cwd(&p_str);
                }
            }
        }
    } else if payload == b"133;A" {
        let home = shell::home_dir();
        if let Ok(mut m) = meta.lock() {
            let display_path = m
                .cwd
                .as_deref()
                .map(|p| smart_resize::format_display_path(p, home.as_deref()))
                .unwrap_or_else(|| "~".to_string());
            let rec = HeaderRecord {
                is_root: m.is_root,
                prompt_host: m.prompt_host.clone(),
                display_path,
            };
            if m.headers.len() >= MAX_TRACKED_HEADERS {
                m.headers.pop_front();
            }
            m.headers.push_back(rec);
        }
    } else if payload == b"133;C" {
        if let Ok(mut m) = meta.lock() {
            m.command_active = true;
        }
    } else if payload.starts_with(b"133;D") {
        if let Ok(mut m) = meta.lock() {
            let was_active = m.command_active;
            m.command_active = false;
            if was_active && !is_active_tab.load(Ordering::Acquire) {
                m.has_activity = true;
            }
        }
    } else if payload == b"1337;Clear" {
        if let Ok(mut m) = meta.lock() {
            m.clear_history_requested = true;
            m.ls_blocks.clear();
            m.headers.clear();
        }
    }
}

impl PaneSession {
    pub fn spawn(
        id: u32,
        shell_profile: &str,
        cwd: Option<PathBuf>,
        rows: u16,
        cols: u16,
        scrollback: usize,
        prompt_name: &str,
        wake: Arc<WakeNotifier>,
        initial_active_tab: bool,
    ) -> Result<Self, String> {
        let safe_rows = rows.max(5);
        let safe_cols = cols.max(10);
        let spec = shell::build_spawn_spec(
            shell_profile,
            cwd.clone(),
            safe_rows,
            safe_cols,
            prompt_name,
        );
        let initial_cwd_str = spec.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
        let initial_title = initial_cwd_str
            .as_deref()
            .map(shell::extract_tab_label_from_cwd)
            .unwrap_or_else(|| "SpecTerm".to_string());

        let (pty_raw, mut reader) = NativeConPty::spawn(spec, None)?;
        let pty = Arc::new(pty_raw);

        let clean_prompt_host = crate::config::sanitize_prompt_name(prompt_name);
        let meta = Arc::new(Mutex::new(SessionMeta {
            title: initial_title,
            cwd: initial_cwd_str,
            prompt_host: clean_prompt_host,
            is_root: shell::is_process_elevated(),
            exited: false,
            has_activity: false,
            command_active: false,
            clear_history_requested: false,
            rows: safe_rows,
            cols: safe_cols,
            pty_rows: safe_rows,
            pty_cols: safe_cols,
            primary_smart_cols: safe_cols,
            pending_ls_reflow: false,
            ls_blocks: VecDeque::new(),
            headers: VecDeque::new(),
            pending_drag_v_pos: None,
            pending_drag_is_prompt: false,
            last_tui_drag_pty_resize: None,
        }));
        let dirty = Arc::new(AtomicBool::new(true));
        let is_active_tab = Arc::new(AtomicBool::new(initial_active_tab));
        let pending_winch_wake = Arc::new(AtomicBool::new(false));

        let proxy = SpectreEventProxy {
            meta: Arc::clone(&meta),
            pty: Arc::downgrade(&pty),
            dirty: Arc::clone(&dirty),
            wake: Arc::clone(&wake),
            is_active_tab: Arc::clone(&is_active_tab),
            pending_winch_wake: Arc::clone(&pending_winch_wake),
        };

        let term_cfg = TermConfig {
            scrolling_history: scrollback,
            default_cursor_style: CursorStyle {
                shape: CursorShape::Beam,
                blinking: true,
            },
            osc52: Osc52::OnlyCopy,
            ..TermConfig::default()
        };
        let dims = GridSize {
            cols: safe_cols as usize,
            rows: safe_rows as usize,
        };
        let mut term_val = Term::new(term_cfg, &dims, proxy);
        term_val.is_focused = true;
        let term = Arc::new(Mutex::new(term_val));

        // Spawn dedicated zero-IPC PTY reader + VTE parser thread
        let t_term = Arc::clone(&term);
        let t_meta = Arc::clone(&meta);
        let t_dirty = Arc::clone(&dirty);
        let t_wake = Arc::clone(&wake);
        let t_pty = Arc::downgrade(&pty);
        let t_active = Arc::clone(&is_active_tab);

        std::thread::Builder::new()
            .name(format!("spectre-pty-read-{id}"))
            .spawn(move || {
                let mut buf = vec![0u8; READ_BUF_SIZE];
                let mut processor: Processor<StdSyncHandler> = Processor::new();
                let mut da1_handled = !is_openconsole_active();
                let mut startup_reads: u8 = 0;
                let mut spine_carry: Vec<u8> = Vec::with_capacity(64);
                let mut ls_capture: Option<Vec<u8>> = None;

                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            // Answer OpenConsole's initial startup DA1 (`\x1b[c`) in <0.05ms
                            let mut filtered_buf: Option<Vec<u8>> = None;
                            if !da1_handled {
                                startup_reads = startup_reads.saturating_add(1);
                                let raw = &buf[..n];
                                if let Some(pos) = raw.windows(3).position(|w| w == b"\x1b[c") {
                                    da1_handled = true;
                                    if let Some(p) = t_pty.upgrade() {
                                        let _ = p.write_bytes(b"\x1b[?1;2c".to_vec());
                                    }
                                    let mut out = Vec::with_capacity(n.saturating_sub(3));
                                    out.extend_from_slice(&raw[..pos]);
                                    out.extend_from_slice(&raw[pos + 3..]);
                                    filtered_buf = Some(out);
                                } else if startup_reads >= 3 {
                                    da1_handled = true;
                                }
                            }

                            let raw_payload = filtered_buf.as_deref().unwrap_or(&buf[..n]);
                            if raw_payload.is_empty() {
                                continue;
                            }

                            let translated_buf: Option<Vec<u8>> =
                                if ls_capture.is_some()
                                    || !spine_carry.is_empty()
                                    || may_contain_osc(raw_payload)
                                {
                                    Some(process_custom_osc_and_spine(
                                        raw_payload,
                                        &mut spine_carry,
                                        &mut ls_capture,
                                        &t_meta,
                                        &t_active,
                                    ))
                                } else {
                                    None
                                };
                            let payload = translated_buf.as_deref().unwrap_or(raw_payload);
                            if payload.is_empty() {
                                continue;
                            }

                            let clear_hist = if let Ok(mut m) = t_meta.lock() {
                                std::mem::replace(&mut m.clear_history_requested, false)
                            } else {
                                false
                            };

                            if let Ok(mut term_guard) = t_term.lock() {
                                let was_alt = term_guard.mode().contains(TermMode::ALT_SCREEN);
                                processor.advance(&mut *term_guard, payload);
                                if clear_hist {
                                    term_guard.grid_mut().clear_history();
                                }
                                // Check again in case Title("__CLEAR_TERMINAL__") set the flag inside advance()
                                let post_clear = if let Ok(mut m) = t_meta.lock() {
                                    std::mem::replace(&mut m.clear_history_requested, false)
                                } else {
                                    false
                                };
                                if post_clear {
                                    term_guard.grid_mut().clear_history();
                                }

                                // Smart-reflow primary grid immediately when:
                                // 1) Exiting an alt-screen TUI (`vim`/`htop`/`less`) after the window was resized, OR
                                // 2) An interactive `ls` finished whose columns were wider than the live shrunk window.
                                let now_alt = term_guard.mode().contains(TermMode::ALT_SCREEN);
                                if !now_alt {
                                    if let Ok(mut m) = t_meta.lock() {
                                        let cur_rows = term_guard.grid().screen_lines();
                                        let cur_cols = term_guard.grid().columns();
                                        let exited_alt_resized =
                                            was_alt && (m.primary_smart_cols as usize) != cur_cols;
                                        let ls_overflow =
                                            std::mem::replace(&mut m.pending_ls_reflow, false);
                                        if (exited_alt_resized || ls_overflow)
                                            && (!m.ls_blocks.is_empty() || !m.headers.is_empty())
                                        {
                                            let headers_snap: Vec<HeaderRecord> =
                                                m.headers.iter().cloned().collect();
                                            let _ = smart_resize::smart_reflow_primary_grid(
                                                &mut *term_guard,
                                                cur_rows,
                                                cur_cols,
                                                &mut m.ls_blocks,
                                                &headers_snap,
                                            );
                                            m.primary_smart_cols = cur_cols as u16;
                                        } else if was_alt {
                                            m.primary_smart_cols = cur_cols as u16;
                                        }
                                    }
                                }
                            }

                            t_dirty.store(true, Ordering::Release);
                            t_wake.notify();
                        }
                        Err(_) => break,
                    }
                }

                if let Ok(mut m) = t_meta.lock() {
                    m.exited = true;
                }
                t_dirty.store(true, Ordering::Release);
                t_wake.notify();
            })
            .map_err(|e| format!("failed to spawn PTY reader thread: {e}"))?;

        Ok(Self {
            id,
            shell: shell_profile.to_string(),
            term,
            pty,
            meta,
            dirty,
            is_active_tab,
            pending_winch_wake,
            last_scroll_at: None,
            search_matches: Vec::new(),
            active_match: None,
            hovered_link: None,
        })
    }

    pub fn write_bytes(&self, data: Vec<u8>) {
        if !data.is_empty() {
            let _ = self.pty.write_bytes(data);
        }
    }

    pub fn write_str(&self, s: &str) {
        if !s.is_empty() {
            let _ = self.pty.write_bytes(s.as_bytes().to_vec());
        }
    }

    /// Live 60 FPS visual reflow during window-edge or split-divider drag.
    /// Keeps text, `ls` tables, and `┏━◤SPECTRE` headers smoothly organized in real time
    /// WITHOUT spamming GNU Readline with dozens of `SIGWINCH` signals mid-drag.
    pub fn preview_resize(&self, rows: u16, cols: u16) {
        let safe_rows = rows.max(5);
        let safe_cols = cols.max(10);

        let mut pty_resize_now = false;
        if let (Ok(mut t), Ok(mut m)) = (self.term.lock(), self.meta.lock()) {
            if m.rows == safe_rows && m.cols == safe_cols {
                return;
            }
            let alt_screen = t.mode().contains(TermMode::ALT_SCREEN);
            if alt_screen {
                t.resize(GridSize {
                    cols: safe_cols as usize,
                    rows: safe_rows as usize,
                });
                m.rows = safe_rows;
                m.cols = safe_cols;
                let now = Instant::now();
                let due = m
                    .last_tui_drag_pty_resize
                    .map(|prev| now.duration_since(prev) >= Duration::from_millis(60))
                    .unwrap_or(true);
                if due {
                    m.pty_rows = safe_rows;
                    m.pty_cols = safe_cols;
                    m.last_tui_drag_pty_resize = Some(now);
                    pty_resize_now = true;
                }
            } else {
                // Save Readline's pre-drag vertical cursor offset once at drag start
                if m.pending_drag_v_pos.is_none() {
                    let (v_pos, is_prompt) = smart_resize::measure_cursor_v_pos(&t);
                    m.pending_drag_v_pos = Some(v_pos);
                    m.pending_drag_is_prompt = is_prompt;
                }
                let headers_snap: Vec<HeaderRecord> = m.headers.iter().cloned().collect();
                let _ = smart_resize::smart_reflow_primary_grid(
                    &mut t,
                    safe_rows as usize,
                    safe_cols as usize,
                    &mut m.ls_blocks,
                    &headers_snap,
                );
                m.rows = safe_rows;
                m.cols = safe_cols;
                m.primary_smart_cols = safe_cols;
            }
        }
        if pty_resize_now {
            let _ = self.pty.resize(safe_rows, safe_cols);
        }
        self.dirty.store(true, Ordering::Release);
    }

    /// Full committed resize (called on drag end, Maximize/Restore/Snap, split open/close, zoom).
    /// Synchronizes grid reflow, `ls` re-columnization, header truncation, Readline cursor
    /// alignment, and a single atomic `ResizePseudoConsole` call.
    pub fn resize(&self, rows: u16, cols: u16) {
        let safe_rows = rows.max(5);
        let safe_cols = cols.max(10);

        let mut should_resize_pty = false;
        if let (Ok(mut t), Ok(mut m)) = (self.term.lock(), self.meta.lock()) {
            let grid_changed = m.rows != safe_rows || m.cols != safe_cols;
            let pty_size_changed = m.pty_rows != safe_rows || m.pty_cols != safe_cols;
            let pty_cols_changed = m.pty_cols != safe_cols;
            let saved_drag_v_pos = m.pending_drag_v_pos.take();
            let saved_drag_is_prompt = m.pending_drag_is_prompt;
            m.pending_drag_is_prompt = false;
            m.last_tui_drag_pty_resize = None;

            if !grid_changed && !pty_size_changed {
                return;
            }

            let alt_screen = t.mode().contains(TermMode::ALT_SCREEN);
            if alt_screen {
                if grid_changed {
                    t.resize(GridSize {
                        cols: safe_cols as usize,
                        rows: safe_rows as usize,
                    });
                    m.rows = safe_rows;
                    m.cols = safe_cols;
                }
                if pty_size_changed {
                    m.pty_rows = safe_rows;
                    m.pty_cols = safe_cols;
                    should_resize_pty = true;
                }
            } else {
                let outcome = if grid_changed {
                    let headers_snap: Vec<HeaderRecord> = m.headers.iter().cloned().collect();
                    let out = smart_resize::smart_reflow_primary_grid(
                        &mut t,
                        safe_rows as usize,
                        safe_cols as usize,
                        &mut m.ls_blocks,
                        &headers_snap,
                    );
                    m.rows = safe_rows;
                    m.cols = safe_cols;
                    m.primary_smart_cols = safe_cols;
                    out
                } else {
                    // Grid was already live-reflowed on the last drag frame: inspect active input span
                    let grid = t.grid();
                    let g_cols = grid.columns();
                    let g_rows = grid.screen_lines();
                    let cur_line = grid.cursor.point.line.0.clamp(0, g_rows.saturating_sub(1) as i32) as usize;
                    let mut start_r = cur_line;
                    while start_r > 0
                        && g_cols > 0
                        && grid[Line((start_r - 1) as i32)][Column(g_cols - 1)]
                            .flags
                            .contains(Flags::WRAPLINE)
                    {
                        start_r -= 1;
                    }
                    let mut end_r = cur_line;
                    while end_r + 1 < g_rows
                        && g_cols > 0
                        && grid[Line(end_r as i32)][Column(g_cols - 1)]
                            .flags
                            .contains(Flags::WRAPLINE)
                    {
                        end_r += 1;
                    }
                    let (cur_v_pos, cur_is_prompt) = smart_resize::measure_cursor_v_pos(&t);
                    smart_resize::SmartReflowOutcome {
                        old_v_pos: cur_v_pos,
                        input_start_row: start_r,
                        input_end_row: end_r,
                        is_bash_prompt: cur_is_prompt,
                    }
                };

                if pty_size_changed {
                    if pty_cols_changed
                        && self.shell == "git-bash"
                        && !m.command_active
                        && !self.pty.is_busy()
                    {
                        let (effective_old_v_pos, is_prompt) = match saved_drag_v_pos {
                            Some(v) => (v, saved_drag_is_prompt),
                            None => (outcome.old_v_pos, outcome.is_bash_prompt),
                        };
                        if is_prompt {
                            smart_resize::align_readline_cursor_for_sigwinch(
                                &mut t,
                                effective_old_v_pos,
                                outcome.input_start_row,
                                outcome.input_end_row,
                            );
                            self.pending_winch_wake.store(true, Ordering::Release);
                        }
                    }
                    m.pty_rows = safe_rows;
                    m.pty_cols = safe_cols;
                    should_resize_pty = true;
                }
            }
        }

        if should_resize_pty {
            let _ = self.pty.resize(safe_rows, safe_cols);
        }
        self.dirty.store(true, Ordering::Release);
    }

    pub fn is_busy(&self) -> bool {
        self.pty.is_busy()
    }

    pub fn shutdown(&self) {
        self.pty.shutdown();
    }

    pub fn title(&self) -> String {
        self.meta
            .lock()
            .map(|m| m.title.clone())
            .unwrap_or_else(|_| "SpecTerm".to_string())
    }

    pub fn cwd(&self) -> Option<String> {
        self.meta.lock().ok().and_then(|m| m.cwd.clone())
    }

    pub fn is_root(&self) -> bool {
        self.meta.lock().map(|m| m.is_root).unwrap_or(false)
    }

    pub fn is_exited(&self) -> bool {
        self.meta.lock().map(|m| m.exited).unwrap_or(false)
    }

    pub fn has_activity(&self) -> bool {
        self.meta.lock().map(|m| m.has_activity).unwrap_or(false)
    }

    pub fn clear_activity(&self) {
        if let Ok(mut m) = self.meta.lock() {
            m.has_activity = false;
        }
    }

    pub fn set_active_tab(&self, active: bool) {
        self.is_active_tab.store(active, Ordering::Release);
        if active {
            self.clear_activity();
        }
    }

    pub fn set_focused(&self, focused: bool) {
        if let Ok(mut t) = self.term.lock() {
            if t.is_focused != focused {
                t.is_focused = focused;
                if t.mode().contains(TermMode::FOCUS_IN_OUT) {
                    let seq = if focused { "\x1b[I" } else { "\x1b[O" };
                    let _ = self.pty.write_bytes(seq.as_bytes().to_vec());
                }
                self.dirty.store(true, Ordering::Release);
            }
        }
    }

    pub fn scroll(&mut self, scroll: Scroll) {
        if let Ok(mut t) = self.term.lock() {
            t.scroll_display(scroll);
        }
        self.last_scroll_at = Some(Instant::now());
        self.dirty.store(true, Ordering::Release);
    }

    pub fn scroll_to_bottom(&mut self) {
        if let Ok(mut t) = self.term.lock() {
            if t.grid().display_offset() != 0 {
                t.scroll_display(Scroll::Bottom);
                self.dirty.store(true, Ordering::Release);
            }
        }
    }

    pub fn scroll_to_fraction(&mut self, frac_from_top: f32) {
        if let Ok(mut t) = self.term.lock() {
            let hist = t.grid().history_size();
            if hist > 0 {
                let target_offset = ((1.0 - frac_from_top.clamp(0.0, 1.0)) * hist as f32).round() as i32;
                let cur = t.grid().display_offset() as i32;
                let delta = target_offset - cur;
                if delta != 0 {
                    t.scroll_display(Scroll::Delta(delta));
                }
            }
        }
        self.last_scroll_at = Some(Instant::now());
        self.dirty.store(true, Ordering::Release);
    }

    pub fn has_scrollback(&self) -> bool {
        self.term
            .lock()
            .map(|t| t.grid().history_size() > 0)
            .unwrap_or(false)
    }

    /// Non-blocking selection check so `Ctrl+C` NEVER stalls on `term.lock()` during a 1M-line flood!
    pub fn try_selection_text(&self) -> Option<String> {
        let t = self.term.try_lock().ok()?;
        let s = t.selection_to_string()?;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub fn start_selection(&self, point: Point, side: Side, ty: SelectionType) {
        if let Ok(mut t) = self.term.lock() {
            t.selection = Some(Selection::new(ty, point, side));
            self.dirty.store(true, Ordering::Release);
        }
    }

    pub fn update_selection(&self, point: Point, side: Side) {
        if let Ok(mut t) = self.term.lock() {
            if let Some(sel) = t.selection.as_mut() {
                sel.update(point, side);
                self.dirty.store(true, Ordering::Release);
            }
        }
    }

    pub fn clear_selection(&self) {
        if let Ok(mut t) = self.term.lock() {
            if t.selection.is_some() {
                t.selection = None;
                self.dirty.store(true, Ordering::Release);
            }
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        let t = self.term.lock().ok()?;
        let s = t.selection_to_string()?;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    #[allow(dead_code)]
    pub fn has_selection(&self) -> bool {
        self.term
            .lock()
            .ok()
            .and_then(|t| t.selection.as_ref().map(|s| !s.is_empty()))
            .unwrap_or(false)
    }

    pub fn term_mode(&self) -> TermMode {
        self.term
            .lock()
            .map(|t| *t.mode())
            .unwrap_or_else(|_| TermMode::empty())
    }

    /// Runs full-scrollback search (supports substring, case-sensitive, and regex).
    pub fn update_search(&mut self, query: &str, case_sensitive: bool, use_regex: bool) {
        self.search_matches.clear();
        self.active_match = None;

        if query.is_empty() {
            self.dirty.store(true, Ordering::Release);
            return;
        }

        let pattern = if use_regex {
            if case_sensitive {
                query.to_string()
            } else {
                format!("(?i){query}")
            }
        } else {
            let escaped = regex::escape(query);
            if case_sensitive {
                escaped
            } else {
                format!("(?i){escaped}")
            }
        };

        let re = match Regex::new(&pattern) {
            Ok(r) => r,
            Err(_) => {
                self.dirty.store(true, Ordering::Release);
                return;
            }
        };

        let t = match self.term.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let grid = t.grid();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        let cols = grid.columns();

        let mut line_text = String::with_capacity(cols);
        let mut char_to_col: Vec<usize> = Vec::with_capacity(cols);

        for ln in top..=bottom {
            line_text.clear();
            char_to_col.clear();
            let row = &grid[Line(ln)];
            for c in 0..cols {
                let cell = &row[Column(c)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let start_byte = line_text.len();
                line_text.push(cell.c);
                for _ in start_byte..line_text.len() {
                    char_to_col.push(c);
                }
            }
            let trimmed_len = line_text.trim_end().len();
            let hay = &line_text[..trimmed_len];
            if hay.is_empty() {
                continue;
            }
            for m in re.find_iter(hay) {
                if m.start() >= char_to_col.len() || m.end() == 0 {
                    continue;
                }
                let start_col = char_to_col[m.start()];
                let last_idx = (m.end() - 1).min(char_to_col.len() - 1);
                let end_col = char_to_col[last_idx] + 1;
                self.search_matches.push(SearchMatch {
                    line: Line(ln),
                    start_col,
                    end_col,
                });
                if self.search_matches.len() >= 10_000 {
                    break;
                }
            }
            if self.search_matches.len() >= 10_000 {
                break;
            }
        }
        drop(t);

        if !self.search_matches.is_empty() {
            // Start from the most recent (bottom-most) match
            let idx = self.search_matches.len() - 1;
            self.active_match = Some(idx);
            self.scroll_to_match(idx);
        }
        self.dirty.store(true, Ordering::Release);
    }

    pub fn step_search(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len();
        let next = match self.active_match {
            Some(cur) => {
                if forward {
                    (cur + 1) % len
                } else if cur == 0 {
                    len - 1
                } else {
                    cur - 1
                }
            }
            None => 0,
        };
        self.active_match = Some(next);
        self.scroll_to_match(next);
        self.dirty.store(true, Ordering::Release);
    }

    fn scroll_to_match(&self, idx: usize) {
        if let Some(m) = self.search_matches.get(idx) {
            if let Ok(mut t) = self.term.lock() {
                t.scroll_to_point(Point::new(m.line, Column(m.start_col)));
            }
        }
    }

    pub fn clear_search(&mut self) {
        self.search_matches.clear();
        self.active_match = None;
        self.dirty.store(true, Ordering::Release);
    }

    /// Detect clickable URL (`https://...`) or `file:line(:col)` link under a viewport cell.
    pub fn detect_link_at(&self, vp_row: usize, vp_col: usize) -> Option<HoveredLink> {
        static URL_RE: OnceLock<Regex> = OnceLock::new();
        static FILE_RE: OnceLock<Regex> = OnceLock::new();

        let url_re = URL_RE.get_or_init(|| {
            Regex::new(r#"https?://[^\s"'<>()\[\]{}]+"#).expect("valid url regex")
        });
        let file_re = FILE_RE.get_or_init(|| {
            Regex::new(
                r#"(?:[A-Za-z]:[\\/][^\s"'`<>|:*?]+|(?:\.{1,2}[\\/]|[\\/])[^\s"'`<>|:*?]+|[A-Za-z0-9_.-]+(?:[\\/][A-Za-z0-9_.-]+)+|[A-Za-z0-9_.-]+\.(?:rs|js|mjs|cjs|ts|tsx|jsx|py|go|c|cc|cpp|h|hpp|java|kt|rb|sh|bash|ps1|cmd|bat|json|toml|yaml|yml|xml|html|css|scss|sql|php|md|txt|log|cfg|ini|env))(?::(\d+)(?::(\d+))?)?"#,
            )
            .expect("valid file regex")
        });

        let t = self.term.lock().ok()?;
        let grid = t.grid();
        if vp_row >= grid.screen_lines() || vp_col >= grid.columns() {
            return None;
        }
        let line = Line(vp_row as i32 - grid.display_offset() as i32);
        let row = &grid[line];
        let cols = grid.columns();

        // Check OSC 8 native hyperlink first
        if let Some(hl) = row[Column(vp_col)].hyperlink() {
            let uri = hl.uri().to_string();
            let mut s = vp_col;
            let mut e = vp_col + 1;
            while s > 0
                && row[Column(s - 1)]
                    .hyperlink()
                    .map(|h| h.uri() == uri)
                    .unwrap_or(false)
            {
                s -= 1;
            }
            while e < cols
                && row[Column(e)]
                    .hyperlink()
                    .map(|h| h.uri() == uri)
                    .unwrap_or(false)
            {
                e += 1;
            }
            return Some(HoveredLink {
                row: vp_row,
                start_col: s,
                end_col: e,
                target: LinkTarget::Url(uri),
            });
        }

        let mut text = String::with_capacity(cols);
        let mut byte_to_col: Vec<usize> = Vec::with_capacity(cols);
        for c in 0..cols {
            let cell = &row[Column(c)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let b0 = text.len();
            text.push(cell.c);
            for _ in b0..text.len() {
                byte_to_col.push(c);
            }
        }

        for m in url_re.find_iter(&text) {
            if m.start() < byte_to_col.len() && m.end() > 0 {
                let sc = byte_to_col[m.start()];
                let ec = byte_to_col[(m.end() - 1).min(byte_to_col.len() - 1)] + 1;
                if vp_col >= sc && vp_col < ec {
                    let clean = m
                        .as_str()
                        .trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'));
                    return Some(HoveredLink {
                        row: vp_row,
                        start_col: sc,
                        end_col: sc + clean.chars().count(),
                        target: LinkTarget::Url(clean.to_string()),
                    });
                }
            }
        }

        for caps in file_re.captures_iter(&text) {
            let m = caps.get(0)?;
            if m.start() < byte_to_col.len() && m.end() > 0 {
                let sc = byte_to_col[m.start()];
                let ec = byte_to_col[(m.end() - 1).min(byte_to_col.len() - 1)] + 1;
                if vp_col >= sc && vp_col < ec {
                    let full = m.as_str();
                    let line_num = caps.get(1).and_then(|g| g.as_str().parse::<u32>().ok());
                    let col_num = caps.get(2).and_then(|g| g.as_str().parse::<u32>().ok());
                    let path_only = if let Some(g1) = caps.get(1) {
                        &text[m.start()..g1.start() - 1]
                    } else {
                        full
                    };
                    return Some(HoveredLink {
                        row: vp_row,
                        start_col: sc,
                        end_col: ec,
                        target: LinkTarget::File {
                            path: path_only.to_string(),
                            line: line_num,
                            col: col_num,
                        },
                    });
                }
            }
        }

        None
    }
}
