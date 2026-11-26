//! SpecTerm — Pure Native Rust GPU Terminal for Windows.
//!
//! Architecture:
//! - Zero WebView2, zero Chromium, zero Node/JS/HTML/CSS.
//! - Direct3D 11 + DXGI Premultiplied Alpha SwapChain + DirectComposition + Direct2D + DirectWrite5.
//! - `alacritty_terminal` VTE engine fed directly on the PTY reader thread (hundreds of MB/s).
//! - Bundled modern Microsoft ConPTY (`conpty.dll` + `OpenConsole.exe`) + Win32 Job Objects.
//! - Exact SpecTerm smoky glass look, floating-pill tabs, split panes, overlays, and power features.

#![windows_subsystem = "windows"]

mod config;
mod conpty_backend;
mod genie;
mod input;
mod layout;
mod renderer;
mod session;
mod shell;
mod smart_resize;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::SelectionType;
use alacritty_terminal::term::TermMode;
use config::{LaunchArgs, SpectreConfig};
use genie::MinimizeEffect;
use input::{AppShortcut, Modifiers};
use layout::{
    FrameLayout, HoverState, ProfileMenuItem, ProfileMenuItemKind, SplitDir, SplitNode, Tab,
    DEFAULT_WIN_H, DEFAULT_WIN_W, MIN_WIN_H, MIN_WIN_W, TITLEBAR_H,
};
use renderer::{
    compute_profile_menu_height, hit_test_profile_menu, profile_menu_item_y, BusyConfirmUiState,
    GpuRenderer, ProfileMenuUiState, RenderState, SearchUiState,
};
use session::{LinkTarget, PaneSession, WakeNotifier};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_ESCAPE,
    VK_RETURN,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT,
    ABE_TOP, ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_WAKE: u32 = WM_APP + 1;
const WM_APP_ACTION: u32 = WM_APP + 2;
const TIMER_CURSOR_BREATHE: usize = 1;
const TIMER_SCROLLBAR_FADE: usize = 2;
const TIMER_FRAME_PACE: usize = 3;
const RESIZE_BORDER_DIP: f32 = 6.0;

#[derive(Clone, Copy)]
enum PendingCloseTarget {
    Pane(u32),
    Tab(u32),
}

struct AppState {
    hwnd: HWND,
    renderer: GpuRenderer,
    wake: Arc<WakeNotifier>,
    config: SpectreConfig,
    home_dir: Option<PathBuf>,
    tabs: Vec<Tab>,
    active_tab_idx: usize,
    panes: HashMap<u32, PaneSession>,
    next_tab_id: u32,
    next_pane_id: u32,
    next_split_id: u32,
    // Window / interaction state
    width_dip: f32,
    height_dip: f32,
    dpi: f32,
    maximized: bool,
    window_focused: bool,
    in_size_move: bool,
    drag_over: bool,
    hover: HoverState,
    dragging_divider: Option<u32>,
    dragging_scrollbar: Option<u32>,
    selecting_pane: Option<u32>,
    click_count: u8,
    last_click_at: Option<Instant>,
    last_click_pos: (i32, i32),
    suppress_next_char: bool,
    high_surrogate: Option<u16>,
    // Overlays
    search_open: bool,
    search_query: String,
    search_case: bool,
    search_regex: bool,
    profile_menu_open: bool,
    profile_menu_anchor: Option<(f32, f32)>, // None => anchored under `+`; Some => terminal right-click (x, y)
    profile_items: Vec<ProfileMenuItem>,
    effects_submenu_open: bool,
    effects_submenu_items: Vec<ProfileMenuItem>,
    busy_confirm: Option<(PendingCloseTarget, String)>,
    // Spectre GPU minimize/restore state (0 permanent GPU resources!)
    in_genie: bool,
    pre_minimize_rect: Option<RECT>,
    pre_minimize_phys: Option<(u32, u32)>,
    pre_minimize_dpi: f32,
    was_maximized_before_min: bool,
    // Animation / redraw pacing
    cursor_reset_at: Instant,
    last_pty_wake_at: Instant,
    needs_redraw: bool,
    frame_pace_armed: bool,
    last_render_at: Instant,
    cached_layout: FrameLayout,
}

impl AppState {
    fn new(hwnd: HWND, width_dip: f32, height_dip: f32, dpi: f32, config: SpectreConfig, home_dir: Option<PathBuf>, wake: Arc<WakeNotifier>, launch_args: &LaunchArgs) -> Result<Self, String> {
        let phys_w = (width_dip * dpi / 96.0).round() as u32;
        let phys_h = (height_dip * dpi / 96.0).round() as u32;
        let renderer = GpuRenderer::new(hwnd, phys_w, phys_h, dpi, config.font_size as f32)?;

        let now = Instant::now();
        let initial_layout = FrameLayout::compute(width_dip, height_dip, &[], 0);
        let init_eff = MinimizeEffect::from_id(&config.minimize_effect);
        let profile_items = build_profile_menu_items(init_eff);

        let mut app = Self {
            hwnd,
            renderer,
            wake,
            config,
            home_dir,
            tabs: Vec::new(),
            active_tab_idx: 0,
            panes: HashMap::new(),
            next_tab_id: 1,
            next_pane_id: 1,
            next_split_id: 1,
            width_dip,
            height_dip,
            dpi,
            maximized: false,
            window_focused: true,
            in_size_move: false,
            drag_over: false,
            hover: HoverState::None,
            dragging_divider: None,
            dragging_scrollbar: None,
            selecting_pane: None,
            click_count: 0,
            last_click_at: None,
            last_click_pos: (0, 0),
            suppress_next_char: false,
            high_surrogate: None,
            search_open: false,
            search_query: String::new(),
            search_case: false,
            search_regex: false,
            profile_menu_open: false,
            profile_menu_anchor: None,
            profile_items,
            effects_submenu_open: false,
            effects_submenu_items: build_effects_submenu_items(),
            busy_confirm: None,
            in_genie: false,
            pre_minimize_rect: None,
            pre_minimize_phys: None,
            pre_minimize_dpi: dpi,
            was_maximized_before_min: false,
            cursor_reset_at: now,
            last_pty_wake_at: now - std::time::Duration::from_secs(1),
            needs_redraw: true,
            frame_pace_armed: false,
            last_render_at: now - std::time::Duration::from_secs(1),
            cached_layout: initial_layout,
        };

        let init_shell = launch_args
            .shell
            .clone()
            .unwrap_or_else(|| app.config.default_shell.clone());
        let init_cwd = launch_args.cwd.as_deref().and_then(shell::normalize_cwd);
        app.create_tab(Some(&init_shell), init_cwd);

        if let Some(ref cmd) = launch_args.exec_command {
            if let Some(pane) = app.active_pane() {
                pane.write_str(&format!("{cmd}\r"));
            }
        }

        Ok(app)
    }

    fn recompute_layout(&mut self) {
        self.cached_layout = FrameLayout::compute(
            self.width_dip,
            self.height_dip,
            &self.tabs,
            self.active_tab_idx,
        );
    }

    fn preview_all_pane_sizes(&mut self) {
        self.recompute_layout();
        let pane_rects: Vec<(u32, layout::Rect)> = self
            .cached_layout
            .panes
            .iter()
            .map(|p| (p.pane_id, p.content_rect))
            .collect();
        for (pid, crect) in pane_rects {
            let (rows, cols) = self.renderer.compute_pane_grid_size(crect);
            if let Some(session) = self.panes.get(&pid) {
                session.preview_resize(rows, cols);
            }
        }
    }

    fn sync_all_pane_sizes(&mut self) {
        self.recompute_layout();
        let pane_rects: Vec<(u32, layout::Rect)> = self
            .cached_layout
            .panes
            .iter()
            .map(|p| (p.pane_id, p.content_rect))
            .collect();
        for (pid, crect) in pane_rects {
            let (rows, cols) = self.renderer.compute_pane_grid_size(crect);
            if let Some(session) = self.panes.get(&pid) {
                session.resize(rows, cols);
            }
        }
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab_idx)
    }

    fn active_pane_id(&self) -> Option<u32> {
        self.active_tab().map(|t| t.active_pane)
    }

    fn active_pane(&self) -> Option<&PaneSession> {
        let id = self.active_pane_id()?;
        self.panes.get(&id)
    }

    fn active_pane_mut(&mut self) -> Option<&mut PaneSession> {
        let id = self.active_pane_id()?;
        self.panes.get_mut(&id)
    }

    fn inherited_cwd(&self) -> Option<PathBuf> {
        if !self.config.inherit_cwd {
            return None;
        }
        self.active_pane()
            .and_then(|p| p.cwd())
            .and_then(|s| shell::normalize_cwd(&s))
    }

    fn create_tab(&mut self, shell_override: Option<&str>, cwd_override: Option<PathBuf>) {
        let shell_name = shell_override
            .map(str::to_string)
            .unwrap_or_else(|| self.config.default_shell.clone());
        let cwd = cwd_override.or_else(|| self.inherited_cwd());

        // Compute initial rows/cols for a single full-stage pane
        let stage_w = (self.width_dip - layout::STAGE_PAD_LEFT - layout::STAGE_PAD_RIGHT).max(80.0);
        let stage_h =
            (self.height_dip - TITLEBAR_H - layout::STAGE_PAD_TOP - layout::STAGE_PAD_BOTTOM)
                .max(60.0);
        let (rows, cols) = self.renderer.compute_pane_grid_size(layout::Rect::new(
            0.0, 0.0, stage_w, stage_h,
        ));

        let pane_id = self.next_pane_id;
        self.next_pane_id += 1;
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;

        match PaneSession::spawn(
            pane_id,
            &shell_name,
            cwd,
            rows,
            cols,
            self.config.scrollback as usize,
            &self.config.prompt_name,
            Arc::clone(&self.wake),
            true,
        ) {
            Ok(session) => {
                // Mark previous active tab inactive
                self.update_active_tab_flags(false);
                self.panes.insert(pane_id, session);
                self.tabs.push(Tab {
                    id: tab_id,
                    root: SplitNode::Leaf(pane_id),
                    active_pane: pane_id,
                });
                self.active_tab_idx = self.tabs.len() - 1;
                self.update_active_tab_flags(true);
                self.sync_all_pane_sizes();
                self.mark_dirty();
            }
            Err(_) => {}
        }
    }

    fn split_active_pane(&mut self, dir: SplitDir) {
        let Some(cur_pane_id) = self.active_pane_id() else {
            return;
        };
        // Guard against creating unusable sub-10-column split slivers
        if let Some(pl) = self.cached_layout.panes.iter().find(|p| p.pane_id == cur_pane_id) {
            match dir {
                SplitDir::Vertical if pl.outer_rect.w < 160.0 => return,
                SplitDir::Horizontal if pl.outer_rect.h < 100.0 => return,
                _ => {}
            }
        }
        let (shell_name, cwd) = match self.panes.get(&cur_pane_id) {
            Some(p) => (
                p.shell.clone(),
                if self.config.inherit_cwd {
                    p.cwd().and_then(|s| shell::normalize_cwd(&s))
                } else {
                    None
                },
            ),
            None => (self.config.default_shell.clone(), None),
        };

        let pane_id = self.next_pane_id;
        self.next_pane_id += 1;
        let split_id = self.next_split_id;
        self.next_split_id += 1;

        if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
            tab.root.split_pane(cur_pane_id, pane_id, dir, split_id);
            tab.active_pane = pane_id;
        }
        self.recompute_layout();

        let (rows, cols) = self
            .cached_layout
            .panes
            .iter()
            .find(|p| p.pane_id == pane_id)
            .map(|p| self.renderer.compute_pane_grid_size(p.content_rect))
            .unwrap_or((24, 48));

        match PaneSession::spawn(
            pane_id,
            &shell_name,
            cwd,
            rows,
            cols,
            self.config.scrollback as usize,
            &self.config.prompt_name,
            Arc::clone(&self.wake),
            true,
        ) {
            Ok(session) => {
                if let Some(old) = self.panes.get(&cur_pane_id) {
                    old.set_focused(false);
                }
                self.panes.insert(pane_id, session);
                self.sync_all_pane_sizes();
                self.mark_dirty();
            }
            Err(_) => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab_idx) {
                    tab.root.remove_pane(pane_id);
                    tab.active_pane = cur_pane_id;
                }
                self.recompute_layout();
            }
        }
    }

    fn update_active_tab_flags(&self, active: bool) {
        if let Some(tab) = self.tabs.get(self.active_tab_idx) {
            for pid in tab.all_panes() {
                if let Some(p) = self.panes.get(&pid) {
                    p.set_active_tab(active);
                    p.set_focused(active && pid == tab.active_pane && self.window_focused);
                }
            }
        }
    }

    fn switch_to_tab_idx(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active_tab_idx {
            return;
        }
        self.update_active_tab_flags(false);
        self.active_tab_idx = idx;
        self.update_active_tab_flags(true);
        self.sync_all_pane_sizes();
        if self.search_open {
            self.rerun_search();
        }
        self.mark_dirty();
    }

    fn focus_pane(&mut self, pane_id: u32) {
        let Some(tab) = self.tabs.get_mut(self.active_tab_idx) else {
            return;
        };
        if tab.active_pane == pane_id {
            return;
        }
        let old = tab.active_pane;
        tab.active_pane = pane_id;
        if let Some(p) = self.panes.get(&old) {
            p.set_focused(false);
        }
        if let Some(p) = self.panes.get(&pane_id) {
            p.set_focused(self.window_focused);
        }
        self.reset_cursor_breathe();
        if self.search_open {
            self.rerun_search();
        }
        self.mark_dirty();
    }

    fn request_close_pane(&mut self, pane_id: u32) {
        // Pressing Ctrl+Shift+W a second time while confirm pill is showing confirms immediately
        if matches!(self.busy_confirm, Some((PendingCloseTarget::Pane(id), _)) if id == pane_id) {
            self.force_close_pane(pane_id);
            return;
        }
        if self.config.confirm_close_busy_tab {
            if let Some(p) = self.panes.get(&pane_id) {
                if p.is_busy() {
                    self.busy_confirm = Some((
                        PendingCloseTarget::Pane(pane_id),
                        "A process is still running in this pane.".to_string(),
                    ));
                    self.mark_dirty();
                    return;
                }
            }
        }
        self.force_close_pane(pane_id);
    }

    fn request_close_tab(&mut self, tab_id: u32) {
        if self.config.confirm_close_busy_tab {
            if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                let busy = tab
                    .all_panes()
                    .iter()
                    .any(|pid| self.panes.get(pid).map(|p| p.is_busy()).unwrap_or(false));
                if busy {
                    self.busy_confirm = Some((
                        PendingCloseTarget::Tab(tab_id),
                        "A process is still running in this tab.".to_string(),
                    ));
                    self.mark_dirty();
                    return;
                }
            }
        }
        self.force_close_tab(tab_id);
    }

    fn force_close_pane(&mut self, pane_id: u32) {
        self.busy_confirm = None;
        if let Some(session) = self.panes.remove(&pane_id) {
            session.shutdown();
        }
        // Find which tab owned this pane
        let owner_idx = self
            .tabs
            .iter()
            .position(|t| t.all_panes().contains(&pane_id));
        let Some(t_idx) = owner_idx else {
            return;
        };

        if self.tabs[t_idx].root.pane_count() <= 1 {
            self.tabs.remove(t_idx);
            if self.tabs.is_empty() {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return;
            }
            if self.active_tab_idx >= self.tabs.len() {
                self.active_tab_idx = self.tabs.len() - 1;
            }
            self.update_active_tab_flags(true);
        } else {
            let (_removed, new_focus) = self.tabs[t_idx].root.remove_pane(pane_id);
            if self.tabs[t_idx].active_pane == pane_id {
                if let Some(nf) = new_focus {
                    self.tabs[t_idx].active_pane = nf;
                } else {
                    self.tabs[t_idx].active_pane = self.tabs[t_idx].root.first_pane();
                }
            }
            self.update_active_tab_flags(true);
        }
        self.sync_all_pane_sizes();
        self.mark_dirty();
    }

    fn force_close_tab(&mut self, tab_id: u32) {
        self.busy_confirm = None;
        let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let tab = self.tabs.remove(idx);
        for pid in tab.all_panes() {
            if let Some(s) = self.panes.remove(&pid) {
                s.shutdown();
            }
        }
        if self.tabs.is_empty() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if self.active_tab_idx >= self.tabs.len() {
            self.active_tab_idx = self.tabs.len() - 1;
        }
        self.update_active_tab_flags(true);
        self.sync_all_pane_sizes();
        self.mark_dirty();
    }

    fn save_config_now(&self) {
        if let Some(ref home) = self.home_dir {
            let _ = config::save_config(home, &self.config);
        }
    }

    fn set_font_size(&mut self, new_size: u32) {
        let clamped = new_size.clamp(10, 28);
        if clamped == self.config.font_size {
            return;
        }
        self.config.font_size = clamped;
        self.renderer.set_font_size(clamped as f32);
        self.sync_all_pane_sizes();
        self.save_config_now();
        self.mark_dirty();
    }

    fn adjust_opacity(&mut self, delta: f64) {
        let next = ((self.config.glass_opacity + delta).clamp(0.45, 0.96) * 100.0).round() / 100.0;
        if (next - self.config.glass_opacity).abs() < 0.001 {
            return;
        }
        self.config.glass_opacity = next;
        self.save_config_now();
        self.mark_dirty();
    }

    fn rerun_search(&mut self) {
        let q = self.search_query.clone();
        let cs = self.search_case;
        let rx = self.search_regex;
        if let Some(pane) = self.active_pane_mut() {
            pane.update_search(&q, cs, rx);
        }
        self.mark_dirty();
    }

    fn close_search(&mut self) {
        if self.search_open {
            self.search_open = false;
            if let Some(pane) = self.active_pane_mut() {
                pane.clear_search();
            }
            self.mark_dirty();
        }
    }

    fn copy_active_selection(&mut self) -> bool {
        let text = self.active_pane().and_then(|p| p.selection_text());
        if let Some(t) = text {
            shell::set_clipboard_text(&t);
            if let Some(p) = self.active_pane() {
                p.clear_selection();
            }
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    fn paste_clipboard(&mut self) {
        if let Some(text) = shell::get_clipboard_text() {
            if !text.is_empty() {
                if let Some(pane) = self.active_pane_mut() {
                    pane.scroll_to_bottom();
                    let mode = pane.term_mode();
                    let bytes = input::format_paste_bytes(&text, mode);
                    pane.write_bytes(bytes);
                }
                self.reset_cursor_breathe();
                self.mark_dirty();
            }
        }
    }

    fn handle_shortcut(&mut self, sc: AppShortcut) {
        match sc {
            AppShortcut::NewTab => self.create_tab(None, None),
            AppShortcut::ClosePaneOrTab => {
                if let Some(pid) = self.active_pane_id() {
                    self.request_close_pane(pid);
                }
            }
            AppShortcut::SplitVertical => self.split_active_pane(SplitDir::Vertical),
            AppShortcut::SplitHorizontal => self.split_active_pane(SplitDir::Horizontal),
            AppShortcut::FocusNeighbor(dx, dy) => {
                if let Some(cur) = self.active_pane_id() {
                    if let Some(next) = self.cached_layout.find_neighbor_pane(cur, dx, dy) {
                        self.focus_pane(next);
                    }
                }
            }
            AppShortcut::NextTab => {
                if self.tabs.len() > 1 {
                    let next = (self.active_tab_idx + 1) % self.tabs.len();
                    self.switch_to_tab_idx(next);
                }
            }
            AppShortcut::PrevTab => {
                if self.tabs.len() > 1 {
                    let prev = if self.active_tab_idx == 0 {
                        self.tabs.len() - 1
                    } else {
                        self.active_tab_idx - 1
                    };
                    self.switch_to_tab_idx(prev);
                }
            }
            AppShortcut::SwitchTab(idx) => {
                if idx < self.tabs.len() {
                    self.switch_to_tab_idx(idx);
                }
            }
            AppShortcut::ToggleSearch => {
                self.profile_menu_open = false;
                if self.search_open {
                    self.close_search();
                } else {
                    self.search_open = true;
                    self.rerun_search();
                }
                self.mark_dirty();
            }
            AppShortcut::ToggleProfileMenu => {
                self.search_open = false;
                if self.profile_menu_open && self.profile_menu_anchor.is_none() {
                    self.profile_menu_open = false;
                } else {
                    self.open_profile_menu_at_plus();
                }
                self.mark_dirty();
            }
            AppShortcut::Copy => {
                self.copy_active_selection();
            }
            AppShortcut::Paste => {
                self.paste_clipboard();
            }
            AppShortcut::SmartCtrlC => {
                // Non-blocking check so Ctrl+C fires in <1us even during an infinite `yes` output flood!
                let sel_text = self.active_pane().and_then(|p| p.try_selection_text());
                if let Some(t) = sel_text {
                    shell::set_clipboard_text(&t);
                    if let Some(p) = self.active_pane() {
                        p.clear_selection();
                    }
                    self.mark_dirty();
                } else if let Some(pane) = self.active_pane_mut() {
                    // Send SIGINT (\x03) FIRST before touching term lock!
                    pane.write_bytes(vec![0x03]);
                    if let Ok(mut t) = pane.term.try_lock() {
                        if t.grid().display_offset() != 0 {
                            t.scroll_display(Scroll::Bottom);
                        }
                    }
                }
            }
            AppShortcut::SmartCtrlV => {
                if self.search_open {
                    if let Some(text) = shell::get_clipboard_text() {
                        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            self.search_query.push_str(&clean);
                            self.rerun_search();
                        }
                    }
                    return;
                }
                let alt_screen = self
                    .active_pane()
                    .map(|p| p.term_mode().contains(TermMode::ALT_SCREEN))
                    .unwrap_or(false);
                if alt_screen {
                    // Pass raw Ctrl+V (\x16) to Vim/Neovim visual-block mode!
                    if let Some(pane) = self.active_pane() {
                        pane.write_bytes(vec![0x16]);
                    }
                } else {
                    self.paste_clipboard();
                }
            }
            AppShortcut::FontZoomIn => self.set_font_size(self.config.font_size + 1),
            AppShortcut::FontZoomOut => self.set_font_size(self.config.font_size.saturating_sub(1)),
            AppShortcut::FontZoomReset => self.set_font_size(14),
            AppShortcut::OpacityUp => self.adjust_opacity(0.04),
            AppShortcut::OpacityDown => self.adjust_opacity(-0.04),
            AppShortcut::ScrollPageUp => {
                if let Some(p) = self.active_pane_mut() {
                    p.scroll(Scroll::PageUp);
                    self.arm_scrollbar_fade();
                }
                self.mark_dirty();
            }
            AppShortcut::ScrollPageDown => {
                if let Some(p) = self.active_pane_mut() {
                    p.scroll(Scroll::PageDown);
                    self.arm_scrollbar_fade();
                }
                self.mark_dirty();
            }
            AppShortcut::ScrollTop => {
                if let Some(p) = self.active_pane_mut() {
                    p.scroll(Scroll::Top);
                    self.arm_scrollbar_fade();
                }
                self.mark_dirty();
            }
            AppShortcut::ScrollBottom => {
                if let Some(p) = self.active_pane_mut() {
                    p.scroll(Scroll::Bottom);
                    self.arm_scrollbar_fade();
                }
                self.mark_dirty();
            }
        }
    }

    fn close_menus(&mut self) {
        self.profile_menu_open = false;
        self.profile_menu_anchor = None;
        self.effects_submenu_open = false;
    }

    fn open_profile_menu_at_plus(&mut self) {
        let active_eff = MinimizeEffect::from_id(&self.config.minimize_effect);
        self.profile_items = build_profile_menu_items(active_eff);
        self.profile_menu_anchor = None;
        self.effects_submenu_open = false;
        self.profile_menu_open = true;
    }

    fn open_terminal_context_menu(&mut self, x: f32, y: f32) {
        let has_sel = self
            .active_pane()
            .and_then(|p| p.try_selection_text())
            .is_some();
        let active_eff = MinimizeEffect::from_id(&self.config.minimize_effect);
        self.profile_items = build_terminal_context_menu_items(has_sel, active_eff);
        self.profile_menu_anchor = Some((x, y));
        self.effects_submenu_open = false;
        self.profile_menu_open = true;
    }

    /// Computes exact clamped screen-space rect for whichever menu is currently open
    /// (either anchored beneath `+` or dynamically positioned at the terminal right-click cursor).
    fn active_menu_rect(&self) -> layout::Rect {
        let base = self.cached_layout.profile_menu_rect;
        let total_h = compute_profile_menu_height(&self.profile_items);
        if let Some((cx, cy)) = self.profile_menu_anchor {
            let w = 248.0;
            let margin = 8.0;
            let x = if cx + w + margin <= self.width_dip {
                cx
            } else {
                (cx - w).max(margin)
            }
            .clamp(margin, (self.width_dip - w - margin).max(margin));
            let min_y = TITLEBAR_H + 4.0;
            let y = if cy + total_h + margin <= self.height_dip {
                cy
            } else {
                (cy - total_h).max(min_y)
            }
            .clamp(min_y, (self.height_dip - total_h - margin).max(min_y));
            layout::Rect::new(x, y, w, total_h)
        } else {
            layout::Rect::new(base.x, base.y, base.w, total_h)
        }
    }

    /// Computes clamped screen-space rect for the cascading `Minimize Effect` submenu card,
    /// docked smoothly to the right of the trigger row (or flipped left near window right edge).
    fn active_submenu_rect(&self) -> layout::Rect {
        let menu_rect = self.active_menu_rect();
        let trigger_idx = self
            .profile_items
            .iter()
            .position(|it| matches!(it.kind, ProfileMenuItemKind::EffectsSubmenu))
            .unwrap_or(0);
        let row_y = profile_menu_item_y(&self.profile_items, menu_rect, trigger_idx);
        let sub_w = 228.0;
        let sub_h = compute_profile_menu_height(&self.effects_submenu_items);
        let margin = 8.0;
        let gap = 4.0;
        let x = if menu_rect.right() + gap + sub_w + margin <= self.width_dip {
            menu_rect.right() + gap
        } else {
            (menu_rect.x - gap - sub_w).max(margin)
        }
        .clamp(margin, (self.width_dip - sub_w - margin).max(margin));
        let min_y = TITLEBAR_H + 4.0;
        let y = (row_y - 4.0).clamp(min_y, (self.height_dip - sub_h - margin).max(min_y));
        layout::Rect::new(x, y, sub_w, sub_h)
    }

    fn set_minimize_effect(&mut self, effect: MinimizeEffect) {
        self.config.minimize_effect = effect.id().to_string();
        genie::set_dwm_transitions_disabled(self.hwnd, effect != MinimizeEffect::None);
        if let Some(ref home) = self.home_dir {
            let _ = config::save_config(home, &self.config);
        }
    }

    fn execute_submenu_item(&mut self, idx: usize) {
        let Some(item) = self.effects_submenu_items.get(idx).cloned() else {
            return;
        };
        if let ProfileMenuItemKind::MinimizeEffect(id) = item.kind {
            self.set_minimize_effect(MinimizeEffect::from_id(&id));
        }
        self.close_menus();
        self.mark_dirty();
    }

    fn execute_profile_menu_item(&mut self, idx: usize) {
        let Some(item) = self.profile_items.get(idx).cloned() else {
            return;
        };
        if !item.enabled {
            return;
        }
        if matches!(item.kind, ProfileMenuItemKind::EffectsSubmenu) {
            self.effects_submenu_open = !self.effects_submenu_open;
            self.mark_dirty();
            return;
        }
        self.close_menus();
        match item.kind {
            ProfileMenuItemKind::Copy => {
                self.copy_active_selection();
            }
            ProfileMenuItemKind::Paste => {
                self.paste_clipboard();
            }
            ProfileMenuItemKind::ClearTerminal => {
                if let Some(pane) = self.active_pane_mut() {
                    pane.scroll_to_bottom();
                    pane.clear_selection();
                    // Send Ctrl+L (\x0c) for bash/readline clear + clear scrollback cleanly
                    pane.write_bytes(vec![0x0c]);
                }
            }
            ProfileMenuItemKind::Find => {
                self.search_open = true;
                self.rerun_search();
            }
            ProfileMenuItemKind::EffectsSubmenu | ProfileMenuItemKind::MinimizeEffect(_) => {}
            ProfileMenuItemKind::Shell(id) => self.create_tab(Some(&id), None),
            ProfileMenuItemKind::SplitVertical => self.split_active_pane(SplitDir::Vertical),
            ProfileMenuItemKind::SplitHorizontal => self.split_active_pane(SplitDir::Horizontal),
            ProfileMenuItemKind::ExplorerContextInstall => {
                let _ = config::set_explorer_context_menu(true);
            }
            ProfileMenuItemKind::ExplorerContextUninstall => {
                let _ = config::set_explorer_context_menu(false);
            }
        }
        self.mark_dirty();
    }

    /// Plays the selected hardware GPU minimize effect into the Windows taskbar, then minimizes
    /// the real HWND and immediately frees 100% of temporary GPU/overlay resources.
    fn minimize_with_genie(&mut self, mid_hook: genie::MidFrameHook<'_>) {
        if self.in_genie {
            return;
        }
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return;
            }
            let mut wr = RECT::default();
            if GetWindowRect(self.hwnd, &mut wr).is_err() {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                return;
            }
            self.in_genie = true;
            self.pre_minimize_rect = Some(wr);
            self.pre_minimize_phys = Some((
                (wr.right - wr.left).max(16) as u32,
                (wr.bottom - wr.top).max(16) as u32,
            ));
            self.pre_minimize_dpi = self.dpi;
            self.was_maximized_before_min = IsZoomed(self.hwnd).as_bool();
            self.close_menus();
            self.hover = HoverState::None;

            let hwnd = self.hwnd;
            let effect = MinimizeEffect::from_id(&self.config.minimize_effect);
            if effect == MinimizeEffect::None {
                genie::set_dwm_transitions_disabled(hwnd, false);
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                self.in_genie = false;
                return;
            }
            genie::set_dwm_transitions_disabled(hwnd, true);

            // Render fresh frame and capture exact pre-Present backbuffer on the GPU (<0.05ms)
            let played = if let Some(snapshot_tex) = self.render_and_capture_snapshot() {
                let d3d = self.renderer.d3d_device().clone();
                let (dcomp, main_vis, main_sc) = self.renderer.dcomp_handoff();
                genie::play_genie_transition(
                    hwnd,
                    &d3d,
                    &dcomp,
                    &main_vis,
                    &main_sc,
                    &snapshot_tex,
                    wr,
                    effect,
                    true,
                    || {
                        let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
                    },
                    || {},
                    mid_hook,
                )
                // `snapshot_tex`, `d3d`, & handoff refs drop right here -> 0 bytes retained!
            } else {
                false
            };
            if !played {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            self.in_genie = false;
        }
    }

    /// Plays the selected hardware GPU reverse transition OUT of the Windows taskbar back into
    /// the exact 1:1 live terminal window, then frees 100% of temporary GPU/overlay resources.
    fn restore_with_genie(&mut self, mid_hook: genie::MidFrameHook<'_>) {
        if self.in_genie {
            return;
        }
        unsafe {
            if !IsIconic(self.hwnd).as_bool() {
                return;
            }
            self.in_genie = true;
            let hwnd = self.hwnd;
            let effect = MinimizeEffect::from_id(&self.config.minimize_effect);
            if effect == MinimizeEffect::None {
                genie::set_dwm_transitions_disabled(hwnd, false);
                let cmd = if self.was_maximized_before_min {
                    SW_MAXIMIZE
                } else {
                    SW_RESTORE
                };
                let _ = ShowWindow(hwnd, cmd);
                let _ = SetForegroundWindow(hwnd);
                self.in_genie = false;
                return;
            }
            genie::set_dwm_transitions_disabled(hwnd, true);

            let target_rect = self.pre_minimize_rect.unwrap_or(RECT {
                left: 250,
                top: 110,
                right: 250 + DEFAULT_WIN_W as i32,
                bottom: 110 + DEFAULT_WIN_H as i32,
            });
            // Guarantee exact 1:1 physical swapchain & DIP layout match before capturing restore
            // snapshot so text NEVER appears stretched or oversized during restore!
            let (pw, ph) = self.pre_minimize_phys.unwrap_or((
                (target_rect.right - target_rect.left).max(16) as u32,
                (target_rect.bottom - target_rect.top).max(16) as u32,
            ));
            let restore_dpi = self.pre_minimize_dpi.max(96.0);
            self.dpi = restore_dpi;
            self.width_dip = pw as f32 * 96.0 / restore_dpi;
            self.height_dip = ph as f32 * 96.0 / restore_dpi;
            self.maximized = self.was_maximized_before_min;
            self.renderer.resize(pw, ph, restore_dpi);
            self.recompute_layout();

            // Render live focused state cleanly into the full-size backbuffer before blooming
            self.window_focused = true;
            self.reset_cursor_breathe();
            self.update_active_tab_flags(true);

            let cmd = if self.was_maximized_before_min {
                SW_MAXIMIZE
            } else {
                SW_RESTORE
            };

            let played = if let Some(snapshot_tex) = self.render_and_capture_snapshot() {
                let d3d = self.renderer.d3d_device().clone();
                let (dcomp, main_vis, main_sc) = self.renderer.dcomp_handoff();
                genie::play_genie_transition(
                    hwnd,
                    &d3d,
                    &dcomp,
                    &main_vis,
                    &main_sc,
                    &snapshot_tex,
                    target_rect,
                    effect,
                    false,
                    || {},
                    || {
                        let _ = ShowWindow(hwnd, cmd);
                        let _ = SetForegroundWindow(hwnd);
                        self.render_if_needed(true);
                    },
                    mid_hook,
                )
            } else {
                false
            };

            if !played {
                let _ = ShowWindow(hwnd, cmd);
                let _ = SetForegroundWindow(hwnd);
                self.render_if_needed(true);
            }
            self.update_focus_timers();
            self.in_genie = false;
        }
    }

    fn reset_cursor_breathe(&mut self) {
        self.cursor_reset_at = Instant::now();
    }

    fn arm_scrollbar_fade(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_SCROLLBAR_FADE, 40, None);
        }
    }

    fn update_focus_timers(&self) {
        unsafe {
            if self.window_focused {
                // Lightweight 20 FPS breathing tick ONLY during active fade phase when idle & focused
                SetTimer(Some(self.hwnd), TIMER_CURSOR_BREATHE, 50, None);
            } else {
                // ZERO timers when unfocused -> 0.0% idle CPU!
                let _ = KillTimer(Some(self.hwnd), TIMER_CURSOR_BREATHE);
            }
        }
    }

    fn mark_dirty(&mut self) {
        self.needs_redraw = true;
    }

    fn any_visible_pane_dirty(&self) -> bool {
        self.panes
            .values()
            .any(|p| p.dirty.swap(false, Ordering::AcqRel))
    }

    /// Automatically close any pane whose shell exited cleanly (`exit` / `Ctrl+D`).
    fn reap_exited_panes(&mut self) -> bool {
        let exited_ids: Vec<u32> = self
            .panes
            .iter()
            .filter_map(|(&id, p)| p.is_exited().then_some(id))
            .collect();
        if exited_ids.is_empty() {
            return false;
        }
        for pid in exited_ids {
            self.force_close_pane(pid);
            if self.tabs.is_empty() {
                return true;
            }
        }
        true
    }

    fn render_if_needed(&mut self, force: bool) {
        let pty_dirty = self.any_visible_pane_dirty();
        if !force && !self.needs_redraw && !pty_dirty {
            return;
        }
        let _ = self.render_core(false);
    }

    fn render_and_capture_snapshot(
        &mut self,
    ) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.any_visible_pane_dirty();
        self.render_core(true)
    }

    fn render_core(
        &mut self,
        capture_snapshot: bool,
    ) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.needs_redraw = false;

        let now = Instant::now();
        self.last_render_at = now;
        let phase = (now.saturating_duration_since(self.cursor_reset_at).as_secs_f32() / 1.15) % 1.0;

        let (active_idx, total_matches) = self
            .active_pane()
            .map(|p| (p.active_match, p.search_matches.len()))
            .unwrap_or((None, 0));

        let (busy_open, busy_msg) = match &self.busy_confirm {
            Some((_, msg)) => (true, msg.as_str()),
            None => (false, ""),
        };

        let menu_origin = self.active_menu_rect();
        let submenu_origin = self.active_submenu_rect();
        let rstate = RenderState {
            layout: &self.cached_layout,
            tabs: &self.tabs,
            active_tab_idx: self.active_tab_idx,
            panes: &self.panes,
            glass_opacity: self.config.glass_opacity as f32,
            maximized: self.maximized,
            window_focused: self.window_focused,
            drag_over: self.drag_over,
            hover: self.hover,
            dragging_divider: self.dragging_divider,
            cursor_phase: phase,
            now,
            search: SearchUiState {
                open: self.search_open,
                query: &self.search_query,
                case_sensitive: self.search_case,
                regex: self.search_regex,
                active_idx,
                total_matches,
            },
            profile_menu: ProfileMenuUiState {
                open: self.profile_menu_open,
                items: &self.profile_items,
                origin: menu_origin,
                submenu_open: self.profile_menu_open && self.effects_submenu_open,
                submenu_items: &self.effects_submenu_items,
                submenu_origin,
                active_effect_id: &self.config.minimize_effect,
            },
            busy_confirm: BusyConfirmUiState {
                open: busy_open,
                message: busy_msg,
            },
        };

        if capture_snapshot {
            self.renderer.render_and_capture(&rstate)
        } else {
            self.renderer.render(&rstate);
            None
        }
    }

    fn shutdown_all(&mut self) {
        for (_, session) in self.panes.drain() {
            session.shutdown();
        }
    }

    fn px_to_dip(&self, px: i32) -> f32 {
        px as f32 * 96.0 / self.dpi
    }

    /// Map DIP coordinates inside a pane to `(pane_id, vp_row, vp_col, grid_point, side)`.
    fn hit_test_pane_cell(&self, x: f32, y: f32) -> Option<(u32, usize, usize, Point, Side)> {
        let metrics = self.renderer.cell_metrics();
        for pl in &self.cached_layout.panes {
            if pl.outer_rect.contains(x, y) {
                let rel_x = (x - pl.content_rect.x).max(0.0);
                let rel_y = (y - pl.content_rect.y).max(0.0);
                let col_f = rel_x / metrics.cell_w;
                let row = (rel_y / metrics.cell_h).floor() as usize;
                let col = col_f.floor() as usize;
                let side = if col_f.fract() < 0.5 {
                    Side::Left
                } else {
                    Side::Right
                };
                if let Some(p) = self.panes.get(&pl.pane_id) {
                    if let Ok(t) = p.term.lock() {
                        let grid = t.grid();
                        let clamped_row = row.min(grid.screen_lines().saturating_sub(1));
                        let clamped_col = col.min(grid.columns().saturating_sub(1));
                        let line = Line(clamped_row as i32 - grid.display_offset() as i32);
                        return Some((
                            pl.pane_id,
                            clamped_row,
                            clamped_col,
                            Point::new(line, Column(clamped_col)),
                            side,
                        ));
                    }
                }
            }
        }
        None
    }

    fn compute_hover(&self, x: f32, y: f32) -> HoverState {
        let l = &self.cached_layout;
        if self.busy_confirm.is_some() {
            if l.busy_close_rect.contains(x, y) {
                return HoverState::BusyClose;
            }
            if l.busy_cancel_rect.contains(x, y) {
                return HoverState::BusyCancel;
            }
        }
        if self.profile_menu_open {
            if self.effects_submenu_open {
                let sub_rect = self.active_submenu_rect();
                if let Some(idx) = hit_test_profile_menu(&self.effects_submenu_items, sub_rect, x, y) {
                    return HoverState::SubmenuItem(idx);
                }
            }
            let menu_rect = self.active_menu_rect();
            if let Some(idx) = hit_test_profile_menu(&self.profile_items, menu_rect, x, y) {
                return HoverState::ProfileItem(idx);
            }
        }
        if self.search_open {
            if l.search_case_rect.contains(x, y) {
                return HoverState::SearchCase;
            }
            if l.search_regex_rect.contains(x, y) {
                return HoverState::SearchRegex;
            }
            if l.search_prev_rect.contains(x, y) {
                return HoverState::SearchPrev;
            }
            if l.search_next_rect.contains(x, y) {
                return HoverState::SearchNext;
            }
            if l.search_close_rect.contains(x, y) {
                return HoverState::SearchClose;
            }
        }
        if l.btn_close_rect.contains(x, y) {
            return HoverState::WinClose;
        }
        if l.btn_max_rect.contains(x, y) {
            return HoverState::WinMax;
        }
        if l.btn_min_rect.contains(x, y) {
            return HoverState::WinMin;
        }
        if l.new_tab_rect.contains(x, y) {
            return HoverState::NewTab;
        }
        for tr in &l.tabs {
            if tr.close_rect.contains(x, y) {
                return HoverState::TabClose(tr.tab_id);
            }
            if tr.rect.contains(x, y) {
                return HoverState::Tab(tr.tab_id);
            }
        }
        for d in &l.dividers {
            if d.hit_rect.contains(x, y) {
                return HoverState::Divider(d.split_id);
            }
        }
        HoverState::None
    }

    fn update_cursor_icon(&self, x: f32, y: f32) {
        unsafe {
            let mut cursor_id = IDC_ARROW;
            if let Some(div_id) = self.dragging_divider {
                if let Some(d) = self.cached_layout.dividers.iter().find(|d| d.split_id == div_id) {
                    cursor_id = match d.dir {
                        SplitDir::Vertical => IDC_SIZEWE,
                        SplitDir::Horizontal => IDC_SIZENS,
                    };
                }
            } else {
                match self.hover {
                    HoverState::Divider(id) => {
                        if let Some(d) = self.cached_layout.dividers.iter().find(|d| d.split_id == id) {
                            cursor_id = match d.dir {
                                SplitDir::Vertical => IDC_SIZEWE,
                                SplitDir::Horizontal => IDC_SIZENS,
                            };
                        }
                    }
                    HoverState::ProfileItem(idx) => {
                        if self.profile_items.get(idx).map(|i| i.enabled).unwrap_or(false) {
                            cursor_id = IDC_HAND;
                        }
                    }
                    HoverState::SubmenuItem(_)
                    | HoverState::TabClose(_)
                    | HoverState::NewTab
                    | HoverState::WinMin
                    | HoverState::WinMax
                    | HoverState::WinClose
                    | HoverState::SearchCase
                    | HoverState::SearchRegex
                    | HoverState::SearchPrev
                    | HoverState::SearchNext
                    | HoverState::SearchClose
                    | HoverState::BusyClose
                    | HoverState::BusyCancel => {
                        cursor_id = IDC_HAND;
                    }
                    HoverState::None => {
                        if y >= TITLEBAR_H {
                            let has_hovered_link = self
                                .active_pane()
                                .map(|p| p.hovered_link.is_some())
                                .unwrap_or(false);
                            if has_hovered_link {
                                cursor_id = IDC_HAND;
                            } else if self.cached_layout.stage_rect.contains(x, y) {
                                cursor_id = IDC_IBEAM;
                            }
                        }
                    }
                    HoverState::Tab(_) => {}
                }
            }
            if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(hcur));
            }
        }
    }
}

fn build_profile_menu_items(active_effect: MinimizeEffect) -> Vec<ProfileMenuItem> {
    let mut items = Vec::new();
    for prof in shell::available_shell_profiles() {
        if prof.available {
            items.push(ProfileMenuItem {
                label: prof.label,
                tag: if prof.id == "git-bash" {
                    "Default".into()
                } else {
                    String::new()
                },
                kind: ProfileMenuItemKind::Shell(prof.id),
                divider_before: false,
                enabled: true,
            });
        }
    }
    items.push(ProfileMenuItem {
        label: "Minimize Effect".into(),
        tag: format!("{}  ▸", active_effect.label()),
        kind: ProfileMenuItemKind::EffectsSubmenu,
        divider_before: true,
        enabled: true,
    });
    items.push(ProfileMenuItem {
        label: "Split Right".into(),
        tag: "Alt+Shift+D".into(),
        kind: ProfileMenuItemKind::SplitVertical,
        divider_before: true,
        enabled: true,
    });
    items.push(ProfileMenuItem {
        label: "Split Down".into(),
        tag: "Alt+Shift+-".into(),
        kind: ProfileMenuItemKind::SplitHorizontal,
        divider_before: false,
        enabled: true,
    });
    items.push(ProfileMenuItem {
        label: "Add Explorer Context Menu".into(),
        tag: String::new(),
        kind: ProfileMenuItemKind::ExplorerContextInstall,
        divider_before: true,
        enabled: true,
    });
    items.push(ProfileMenuItem {
        label: "Remove Explorer Context Menu".into(),
        tag: String::new(),
        kind: ProfileMenuItemKind::ExplorerContextUninstall,
        divider_before: false,
        enabled: true,
    });
    items
}

fn build_effects_submenu_items() -> Vec<ProfileMenuItem> {
    MinimizeEffect::ALL
        .iter()
        .map(|&eff| ProfileMenuItem {
            label: eff.label().into(),
            tag: eff.short_tag().into(),
            kind: ProfileMenuItemKind::MinimizeEffect(eff.id().into()),
            divider_before: eff == MinimizeEffect::None,
            enabled: true,
        })
        .collect()
}

fn build_terminal_context_menu_items(
    has_selection: bool,
    active_effect: MinimizeEffect,
) -> Vec<ProfileMenuItem> {
    let mut items = vec![
        ProfileMenuItem {
            label: "Copy".into(),
            tag: "Ctrl+Shift+C".into(),
            kind: ProfileMenuItemKind::Copy,
            divider_before: false,
            enabled: has_selection,
        },
        ProfileMenuItem {
            label: "Paste".into(),
            tag: "Ctrl+Shift+V".into(),
            kind: ProfileMenuItemKind::Paste,
            divider_before: false,
            enabled: true,
        },
        ProfileMenuItem {
            label: "Clear".into(),
            tag: "Ctrl+L".into(),
            kind: ProfileMenuItemKind::ClearTerminal,
            divider_before: false,
            enabled: true,
        },
        ProfileMenuItem {
            label: "Find...".into(),
            tag: "Ctrl+Shift+F".into(),
            kind: ProfileMenuItemKind::Find,
            divider_before: false,
            enabled: true,
        },
        ProfileMenuItem {
            label: "Split Right".into(),
            tag: "Alt+Shift+D".into(),
            kind: ProfileMenuItemKind::SplitVertical,
            divider_before: true,
            enabled: true,
        },
        ProfileMenuItem {
            label: "Split Down".into(),
            tag: "Alt+Shift+-".into(),
            kind: ProfileMenuItemKind::SplitHorizontal,
            divider_before: false,
            enabled: true,
        },
    ];

    let mut first_shell = true;
    for prof in shell::available_shell_profiles() {
        if prof.available {
            items.push(ProfileMenuItem {
                label: prof.label,
                tag: if prof.id == "git-bash" {
                    "Default".into()
                } else {
                    String::new()
                },
                kind: ProfileMenuItemKind::Shell(prof.id),
                divider_before: first_shell,
                enabled: true,
            });
            first_shell = false;
        }
    }

    // Permanent Minimize Effect submenu directly underneath the Shell Profiles group
    items.push(ProfileMenuItem {
        label: "Minimize Effect".into(),
        tag: format!("{}  ▸", active_effect.label()),
        kind: ProfileMenuItemKind::EffectsSubmenu,
        divider_before: true,
        enabled: true,
    });

    items.push(ProfileMenuItem {
        label: "Add Explorer Context Menu".into(),
        tag: String::new(),
        kind: ProfileMenuItemKind::ExplorerContextInstall,
        divider_before: true,
        enabled: true,
    });
    items.push(ProfileMenuItem {
        label: "Remove Explorer Context Menu".into(),
        tag: String::new(),
        kind: ProfileMenuItemKind::ExplorerContextUninstall,
        divider_before: false,
        enabled: true,
    });
    items
}

// ── Win32 Taskbar-Safe Maximize Guard (ported from win_maximize.rs) ──

unsafe fn get_effective_work_area(hwnd: HWND) -> Option<(RECT, RECT)> {
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if monitor.is_invalid() {
        return None;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
        return None;
    }
    let mut work = mi.rcWork;
    let mon = mi.rcMonitor;

    if work == mon {
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: HWND::default(),
            uCallbackMessage: 0,
            uEdge: ABE_BOTTOM,
            rc: RECT::default(),
            lParam: LPARAM(0),
        };
        let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
        if (state & ABS_AUTOHIDE as usize) != 0 {
            let got_pos = SHAppBarMessage(ABM_GETTASKBARPOS, &mut abd) != 0;
            let edge = if got_pos { abd.uEdge } else { ABE_BOTTOM };
            match edge {
                ABE_LEFT => work.left += 1,
                ABE_TOP => work.top += 1,
                ABE_RIGHT => work.right -= 1,
                _ => work.bottom -= 1,
            }
        }
    }
    Some((work, mon))
}

#[inline]
fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;

    // Messages that may arrive before `AppState` is attached (during CreateWindowExW)
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCACTIVATE => return LRESULT(1),
        WM_GETMINMAXINFO => {
            if lparam.0 != 0 {
                let mmi = lparam.0 as *mut MINMAXINFO;
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                (*mmi).ptMinTrackSize.x = (MIN_WIN_W * dpi / 96.0).round() as i32;
                (*mmi).ptMinTrackSize.y = (MIN_WIN_H * dpi / 96.0).round() as i32;
                if let Some((work, mon)) = get_effective_work_area(hwnd) {
                    let max_w = work.right - work.left;
                    let max_h = work.bottom - work.top;
                    (*mmi).ptMaxPosition.x = work.left - mon.left;
                    (*mmi).ptMaxPosition.y = work.top - mon.top;
                    (*mmi).ptMaxSize.x = max_w;
                    (*mmi).ptMaxSize.y = max_h;
                    if (*mmi).ptMaxTrackSize.x < max_w {
                        (*mmi).ptMaxTrackSize.x = max_w;
                    }
                    if (*mmi).ptMaxTrackSize.y < max_h {
                        (*mmi).ptMaxTrackSize.y = max_h;
                    }
                }
            }
            return LRESULT(0);
        }
        WM_NCCALCSIZE => {
            if wparam.0 != 0 && lparam.0 != 0 {
                if IsZoomed(hwnd).as_bool() {
                    if let Some((work, _mon)) = get_effective_work_area(hwnd) {
                        let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                        let r = &mut (*params).rgrc[0];
                        r.left = r.left.max(work.left);
                        r.top = r.top.max(work.top);
                        r.right = r.right.min(work.right);
                        r.bottom = r.bottom.min(work.bottom);
                    }
                }
                return LRESULT(0);
            }
        }
        _ => {}
    }

    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;

    match msg {
        WM_APP_WAKE => {
            app.wake.clear_pending();
            if app.reap_exited_panes() {
                if !app.tabs.is_empty() {
                    app.render_if_needed(true);
                }
                return LRESULT(0);
            }
            let now = Instant::now();
            app.last_pty_wake_at = now;
            if app.in_genie {
                app.needs_redraw = true;
                return LRESULT(0);
            }
            // Frame-pace at silky 60Hz (16ms) during heavy bursts (e.g. 1M-line cat / ls System32)
            // so we NEVER waste CPU fighting VSync while still rendering interactive keystrokes in 0ms!
            if now.saturating_duration_since(app.last_render_at).as_millis() >= 16 {
                app.render_if_needed(false);
            } else if !app.frame_pace_armed {
                app.frame_pace_armed = true;
                SetTimer(Some(hwnd), TIMER_FRAME_PACE, 16, None);
            }
            LRESULT(0)
        }
        WM_APP_ACTION => {
            // Internal shortcut action trigger (e.g. automation/command hooks)
            match wparam.0 {
                1 => app.handle_shortcut(AppShortcut::ToggleSearch),
                2 => app.handle_shortcut(AppShortcut::SplitVertical),
                3 => app.handle_shortcut(AppShortcut::SplitHorizontal),
                4 => app.handle_shortcut(AppShortcut::ClosePaneOrTab),
                5 => app.handle_shortcut(AppShortcut::ToggleProfileMenu),
                6 => app.handle_shortcut(AppShortcut::NewTab),
                7 => app.handle_shortcut(AppShortcut::SmartCtrlC),
                8 => app.handle_shortcut(AppShortcut::NextTab),
                9 => app.create_tab(Some("powershell"), None),
                10 => app.create_tab(Some("cmd"), None),
                11 => app.handle_shortcut(AppShortcut::Paste),
                12 => {
                    if let Some(pid) = app.active_pane_id() {
                        app.force_close_pane(pid);
                    }
                }
                13 => app.minimize_with_genie(None),
                14 => app.restore_with_genie(None),
                15 => {
                    let mut hold = |_ov: HWND, _p: f32| {
                        std::thread::sleep(std::time::Duration::from_millis(260));
                    };
                    app.minimize_with_genie(Some(&mut hold));
                }
                16 => {
                    let mut hold = |_ov: HWND, _p: f32| {
                        std::thread::sleep(std::time::Duration::from_millis(260));
                    };
                    app.restore_with_genie(Some(&mut hold));
                }
                20..=26 => {
                    let idx = wparam.0 - 20;
                    if let Some(&eff) = MinimizeEffect::ALL.get(idx) {
                        app.set_minimize_effect(eff);
                    }
                }
                _ => {}
            }
            if !app.in_genie && !IsIconic(hwnd).as_bool() {
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND => {
            let cmd = (wparam.0 & 0xFFF0) as u32;
            let effect = MinimizeEffect::from_id(&app.config.minimize_effect);
            if effect != MinimizeEffect::None {
                if cmd == SC_MINIMIZE && !app.in_genie {
                    app.minimize_with_genie(None);
                    return LRESULT(0);
                }
                if cmd == SC_RESTORE && IsIconic(hwnd).as_bool() && !app.in_genie {
                    app.restore_with_genie(None);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PAINT => {
            let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
            if !app.in_genie {
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if app.in_genie {
                return LRESULT(0);
            }
            if wparam.0 == TIMER_FRAME_PACE {
                app.frame_pace_armed = false;
                let _ = KillTimer(Some(hwnd), TIMER_FRAME_PACE);
                app.render_if_needed(false);
            } else if wparam.0 == TIMER_CURSOR_BREATHE {
                if app.window_focused {
                    let now = Instant::now();
                    // Hold cursor crisp & skip extra repaints during active output bursts or flat 1.0 peak
                    let since_pty = now.saturating_duration_since(app.last_pty_wake_at).as_millis();
                    if since_pty >= 250 {
                        let phase =
                            (now.saturating_duration_since(app.cursor_reset_at).as_secs_f32() / 1.15)
                                % 1.0;
                        if phase >= 0.43 {
                            app.render_if_needed(true);
                        }
                    }
                }
            } else if wparam.0 == TIMER_SCROLLBAR_FADE {
                let any_animating = app.panes.values().any(|p| {
                    p.last_scroll_at
                        .map(|t| t.elapsed().as_secs_f32() < 1.2)
                        .unwrap_or(false)
                });
                app.render_if_needed(true);
                if !any_animating {
                    let _ = KillTimer(Some(hwnd), TIMER_SCROLLBAR_FADE);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            app.window_focused = true;
            app.reset_cursor_breathe();
            app.update_active_tab_flags(true);
            app.update_focus_timers();
            if !app.in_genie {
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            app.window_focused = false;
            app.close_menus();
            app.update_active_tab_flags(false);
            // Keep active tab marked active for activity tracking, only unfocus cursor
            if let Some(tab) = app.tabs.get(app.active_tab_idx) {
                for pid in tab.all_panes() {
                    if let Some(p) = app.panes.get(&pid) {
                        p.set_active_tab(true);
                        p.set_focused(false);
                    }
                }
            }
            app.update_focus_timers();
            if !app.in_genie {
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            app.in_size_move = true;
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            app.in_size_move = false;
            app.sync_all_pane_sizes();
            app.render_if_needed(true);
            LRESULT(0)
        }
        WM_SIZE => {
            // CRITICAL: Because WM_NCCALCSIZE returns 0 (frameless), Windows sends SIZE_MINIMIZED
            // with a non-zero iconic stub rect (~160x28). Ignoring SIZE_MINIMIZED keeps the
            // swapchain & PTY grid 100% intact so restoring NEVER stretches giant text!
            if wparam.0 == SIZE_MINIMIZED as usize || IsIconic(hwnd).as_bool() {
                return LRESULT(0);
            }
            let phys_w = (lparam.0 & 0xFFFF) as u32;
            let phys_h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if phys_w > 0 && phys_h > 0 {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                app.dpi = dpi;
                app.width_dip = phys_w as f32 * 96.0 / dpi;
                app.height_dip = phys_h as f32 * 96.0 / dpi;
                app.maximized = IsZoomed(hwnd).as_bool();
                app.renderer.resize(phys_w, phys_h, dpi);
                if app.in_size_move {
                    app.preview_all_pane_sizes();
                } else {
                    app.sync_all_pane_sizes();
                }
                if !app.in_genie {
                    app.render_if_needed(true);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            if lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            app.dpi = new_dpi.max(96.0);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let (sx, sy) = lparam_xy(lparam);
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let lx = app.px_to_dip(sx - wr.left);
            let ly = app.px_to_dip(sy - wr.top);
            let w = app.width_dip;
            let h = app.height_dip;

            // Custom resize borders when windowed
            if !app.maximized {
                let b = RESIZE_BORDER_DIP;
                let left = lx < b;
                let right = lx >= w - b;
                let top = ly < b;
                let bottom = ly >= h - b;
                if top && left {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if top && right {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                if bottom && left {
                    return LRESULT(HTBOTTOMLEFT as isize);
                }
                if bottom && right {
                    return LRESULT(HTBOTTOMRIGHT as isize);
                }
                if left {
                    return LRESULT(HTLEFT as isize);
                }
                if right {
                    return LRESULT(HTRIGHT as isize);
                }
                if top {
                    return LRESULT(HTTOP as isize);
                }
                if bottom {
                    return LRESULT(HTBOTTOM as isize);
                }
            }

            // Draggable empty titlebar space -> native Win32 Aero Snap + double-click maximize!
            if app.cached_layout.drag_region_rect.contains(lx, ly) {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_MOUSEMOVE => {
            let (px, py) = lparam_xy(lparam);
            let x = app.px_to_dip(px);
            let y = app.px_to_dip(py);

            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);

            // Dragging split divider?
            if let Some(div_id) = app.dragging_divider {
                if let Some(div) = app
                    .cached_layout
                    .dividers
                    .iter()
                    .find(|d| d.split_id == div_id)
                    .copied()
                {
                    let ratio = match div.dir {
                        SplitDir::Vertical => {
                            (x - div.container_rect.x) / div.container_rect.w.max(1.0)
                        }
                        SplitDir::Horizontal => {
                            (y - div.container_rect.y) / div.container_rect.h.max(1.0)
                        }
                    };
                    if let Some(tab) = app.tabs.get_mut(app.active_tab_idx) {
                        tab.root.set_split_ratio(div_id, ratio);
                    }
                    app.preview_all_pane_sizes();
                    app.render_if_needed(true);
                }
                return LRESULT(0);
            }

            // Dragging scrollbar thumb?
            if let Some(sb_pid) = app.dragging_scrollbar {
                if let Some(pl) = app
                    .cached_layout
                    .panes
                    .iter()
                    .find(|p| p.pane_id == sb_pid)
                    .copied()
                {
                    let frac = ((y - pl.content_rect.y) / pl.content_rect.h.max(1.0)).clamp(0.0, 1.0);
                    if let Some(pane) = app.panes.get_mut(&sb_pid) {
                        pane.scroll_to_fraction(frac);
                    }
                    app.arm_scrollbar_fade();
                    app.render_if_needed(true);
                }
                return LRESULT(0);
            }

            // Active drag selection?
            if let Some(sel_pid) = app.selecting_pane {
                if let Some((pid, _, _, point, side)) = app.hit_test_pane_cell(x, y) {
                    if pid == sel_pid {
                        if let Some(p) = app.panes.get(&pid) {
                            p.update_selection(point, side);
                        }
                        app.render_if_needed(true);
                    }
                }
                return LRESULT(0);
            }

            let new_hover = app.compute_hover(x, y);
            let hover_changed = new_hover != app.hover;
            app.hover = new_hover;

            // Smooth hover-open / hover-keep for cascading `Minimize Effect` submenu
            let mut submenu_changed = false;
            if app.profile_menu_open {
                let want_sub = match new_hover {
                    HoverState::SubmenuItem(_) => true,
                    HoverState::ProfileItem(idx) => matches!(
                        app.profile_items.get(idx).map(|i| &i.kind),
                        Some(ProfileMenuItemKind::EffectsSubmenu)
                    ),
                    _ => {
                        // Keep open across the narrow gap corridor while moving into the submenu card
                        if app.effects_submenu_open {
                            let sr = app.active_submenu_rect();
                            let bridged = layout::Rect::new(sr.x - 10.0, sr.y - 4.0, sr.w + 20.0, sr.h + 8.0);
                            bridged.contains(x, y)
                        } else {
                            false
                        }
                    }
                };
                if want_sub != app.effects_submenu_open {
                    app.effects_submenu_open = want_sub;
                    submenu_changed = true;
                }
            }

            // Ctrl+Hover link detection
            let mods = Modifiers::from_os();
            let mut link_changed = false;
            if mods.ctrl && y >= TITLEBAR_H {
                if let Some((pid, row, col, _, _)) = app.hit_test_pane_cell(x, y) {
                    if let Some(pane) = app.panes.get_mut(&pid) {
                        let detected = pane.detect_link_at(row, col);
                        if pane.hovered_link != detected {
                            pane.hovered_link = detected;
                            link_changed = true;
                        }
                    }
                }
            } else {
                for pane in app.panes.values_mut() {
                    if pane.hovered_link.is_some() {
                        pane.hovered_link = None;
                        link_changed = true;
                    }
                }
            }

            app.update_cursor_icon(x, y);
            if hover_changed || link_changed || submenu_changed {
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if app.hover != HoverState::None {
                app.hover = HoverState::None;
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut pt_cur = POINT::default();
                let _ = GetCursorPos(&mut pt_cur);
                let mut wr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                let x = app.px_to_dip(pt_cur.x - wr.left);
                let y = app.px_to_dip(pt_cur.y - wr.top);
                app.update_cursor_icon(x, y);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let (px, py) = lparam_xy(lparam);
            let x = app.px_to_dip(px);
            let y = app.px_to_dip(py);
            let mods = Modifiers::from_os();

            // 1. Busy close confirm buttons
            if let Some((target, _)) = app.busy_confirm {
                if app.cached_layout.busy_close_rect.contains(x, y) {
                    match target {
                        PendingCloseTarget::Pane(pid) => app.force_close_pane(pid),
                        PendingCloseTarget::Tab(tid) => app.force_close_tab(tid),
                    }
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                if app.cached_layout.busy_cancel_rect.contains(x, y) {
                    app.busy_confirm = None;
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
            }

            // 2. Profile / terminal context menu + cascading effects submenu clicks
            if app.profile_menu_open {
                if app.effects_submenu_open {
                    let sub_rect = app.active_submenu_rect();
                    if let Some(idx) = hit_test_profile_menu(&app.effects_submenu_items, sub_rect, x, y) {
                        app.execute_submenu_item(idx);
                        app.render_if_needed(true);
                        return LRESULT(0);
                    }
                }
                let menu_rect = app.active_menu_rect();
                if let Some(idx) = hit_test_profile_menu(&app.profile_items, menu_rect, x, y) {
                    app.execute_profile_menu_item(idx);
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                app.close_menus();
                app.render_if_needed(true);
            }

            // 3. Search overlay buttons
            if app.search_open && app.cached_layout.search_bar_rect.contains(x, y) {
                let l = &app.cached_layout;
                if l.search_case_rect.contains(x, y) {
                    app.search_case = !app.search_case;
                    app.rerun_search();
                } else if l.search_regex_rect.contains(x, y) {
                    app.search_regex = !app.search_regex;
                    app.rerun_search();
                } else if l.search_prev_rect.contains(x, y) {
                    if let Some(p) = app.active_pane_mut() {
                        p.step_search(false);
                    }
                } else if l.search_next_rect.contains(x, y) {
                    if let Some(p) = app.active_pane_mut() {
                        p.step_search(true);
                    }
                } else if l.search_close_rect.contains(x, y) {
                    app.close_search();
                }
                app.render_if_needed(true);
                return LRESULT(0);
            }

            // 4. Titlebar controls & tabs
            let l = app.cached_layout.clone();
            if l.btn_close_rect.contains(x, y) {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if l.btn_max_rect.contains(x, y) {
                let cmd = if IsZoomed(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(hwnd, cmd);
                return LRESULT(0);
            }
            if l.btn_min_rect.contains(x, y) {
                app.minimize_with_genie(None);
                return LRESULT(0);
            }
            if l.new_tab_rect.contains(x, y) {
                app.create_tab(None, None);
                app.render_if_needed(true);
                return LRESULT(0);
            }
            for (idx, tr) in l.tabs.iter().enumerate() {
                if tr.close_rect.contains(x, y) {
                    app.request_close_tab(tr.tab_id);
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                if tr.rect.contains(x, y) {
                    app.switch_to_tab_idx(idx);
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
            }

            // 5. Split divider drag start
            for d in &l.dividers {
                if d.hit_rect.contains(x, y) {
                    app.dragging_divider = Some(d.split_id);
                    SetCapture(hwnd);
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
            }

            // 5b. Overlay scrollbar thumb drag start (right 10px edge of pane when scrollback exists)
            for pl in &l.panes {
                let sb_hit = layout::Rect::new(
                    pl.content_rect.right() - 10.0,
                    pl.content_rect.y,
                    10.0,
                    pl.content_rect.h,
                );
                if sb_hit.contains(x, y) {
                    let has_sb = app
                        .panes
                        .get(&pl.pane_id)
                        .map(|p| p.has_scrollback())
                        .unwrap_or(false);
                    if has_sb {
                        app.focus_pane(pl.pane_id);
                        let frac =
                            ((y - pl.content_rect.y) / pl.content_rect.h.max(1.0)).clamp(0.0, 1.0);
                        if let Some(pane) = app.panes.get_mut(&pl.pane_id) {
                            pane.scroll_to_fraction(frac);
                        }
                        app.dragging_scrollbar = Some(pl.pane_id);
                        app.arm_scrollbar_fade();
                        SetCapture(hwnd);
                        app.render_if_needed(true);
                        return LRESULT(0);
                    }
                }
            }

            // 6. Terminal pane click / Ctrl+Click link / TUI mouse / Text selection
            if let Some((pid, row, col, point, side)) = app.hit_test_pane_cell(x, y) {
                app.focus_pane(pid);

                // Ctrl+Click URL or `file:line(:col)`
                if mods.ctrl {
                    if let Some(pane) = app.panes.get(&pid) {
                        if let Some(link) = pane.detect_link_at(row, col) {
                            match link.target {
                                LinkTarget::Url(url) => {
                                    let _ = shell::open_external_url(&url);
                                }
                                LinkTarget::File { path, line, col } => {
                                    let cwd = pane.cwd();
                                    let _ = shell::open_file_location(
                                        &path,
                                        line,
                                        col,
                                        cwd.as_deref(),
                                    );
                                }
                            }
                            return LRESULT(0);
                        }
                    }
                }

                // TUI mouse reporting (bypassed when holding Shift)
                if !mods.shift {
                    if let Some(pane) = app.panes.get(&pid) {
                        let mode = pane.term_mode();
                        if let Some(seq) = input::encode_mouse_event(0, col, row, true, mods, mode) {
                            pane.write_bytes(seq);
                            return LRESULT(0);
                        }
                    }
                }

                // Multi-click detection (1=char, 2=word, 3=line)
                let now = Instant::now();
                let is_multi = app
                    .last_click_at
                    .map(|t| t.elapsed().as_millis() <= 450)
                    .unwrap_or(false)
                    && (px - app.last_click_pos.0).abs() <= 4
                    && (py - app.last_click_pos.1).abs() <= 4;
                app.click_count = if is_multi {
                    (app.click_count % 3) + 1
                } else {
                    1
                };
                app.last_click_at = Some(now);
                app.last_click_pos = (px, py);

                let sel_ty = match app.click_count {
                    2 => SelectionType::Semantic,
                    3 => SelectionType::Lines,
                    _ if mods.alt => SelectionType::Block,
                    _ => SelectionType::Simple,
                };
                if let Some(pane) = app.panes.get(&pid) {
                    pane.start_selection(point, side, sel_ty);
                }
                app.selecting_pane = Some(pid);
                SetCapture(hwnd);
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (px, py) = lparam_xy(lparam);
            let x = app.px_to_dip(px);
            let y = app.px_to_dip(py);
            let mods = Modifiers::from_os();

            if app.dragging_scrollbar.is_some() {
                app.dragging_scrollbar = None;
                let _ = ReleaseCapture();
                app.render_if_needed(true);
                return LRESULT(0);
            }
            if app.dragging_divider.is_some() {
                app.dragging_divider = None;
                let _ = ReleaseCapture();
                app.sync_all_pane_sizes();
                app.render_if_needed(true);
                return LRESULT(0);
            }
            if app.selecting_pane.is_some() {
                app.selecting_pane = None;
                let _ = ReleaseCapture();
                app.render_if_needed(true);
                return LRESULT(0);
            }
            if !mods.shift {
                if let Some((pid, row, col, _, _)) = app.hit_test_pane_cell(x, y) {
                    if let Some(pane) = app.panes.get(&pid) {
                        let mode = pane.term_mode();
                        if let Some(seq) = input::encode_mouse_event(0, col, row, false, mods, mode) {
                            pane.write_bytes(seq);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let was_div = app.dragging_divider.is_some();
            app.dragging_divider = None;
            app.dragging_scrollbar = None;
            app.selecting_pane = None;
            if was_div {
                app.sync_all_pane_sizes();
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let (px, py) = lparam_xy(lparam);
            let x = app.px_to_dip(px);
            let y = app.px_to_dip(py);
            let mods = Modifiers::from_os();

            // Right-click `+` button -> toggle shell profile menu anchored beneath `+`
            if app.cached_layout.new_tab_rect.contains(x, y) {
                if app.profile_menu_open && app.profile_menu_anchor.is_none() {
                    app.profile_menu_open = false;
                } else {
                    app.open_profile_menu_at_plus();
                }
                app.render_if_needed(true);
                return LRESULT(0);
            }

            // Right-click inside terminal: forward to TUI if mouse reporting active (bypass with Shift),
            // otherwise open the floating frosted-glass context menu right at the cursor!
            if let Some((pid, row, col, _, _)) = app.hit_test_pane_cell(x, y) {
                app.focus_pane(pid);
                if !mods.shift {
                    if let Some(pane) = app.panes.get(&pid) {
                        let mode = pane.term_mode();
                        if let Some(seq) = input::encode_mouse_event(2, col, row, true, mods, mode) {
                            pane.write_bytes(seq);
                            return LRESULT(0);
                        }
                    }
                }
                app.open_terminal_context_menu(x, y);
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            let (px, py) = lparam_xy(lparam);
            let x = app.px_to_dip(px);
            let y = app.px_to_dip(py);

            // Middle-click tab -> close tab
            for tr in &app.cached_layout.tabs.clone() {
                if tr.rect.contains(x, y) {
                    app.request_close_tab(tr.tab_id);
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
            }
            // Middle-click terminal -> paste
            if let Some((pid, _, _, _, _)) = app.hit_test_pane_cell(x, y) {
                app.focus_pane(pid);
                app.paste_clipboard();
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let mods = Modifiers::from_os();
            if mods.ctrl {
                if delta > 0 {
                    app.set_font_size(app.config.font_size + 1);
                } else if delta < 0 {
                    app.set_font_size(app.config.font_size.saturating_sub(1));
                }
                app.render_if_needed(true);
                return LRESULT(0);
            }

            let lines = ((delta.abs() / 120).max(1) * 3) as i32;
            let up = delta > 0;
            if let Some(pane) = app.active_pane_mut() {
                let mode = pane.term_mode();
                if mode.intersects(TermMode::MOUSE_MODE) && !mods.shift {
                    let btn = if up { 64 } else { 65 };
                    if let Some(seq) = input::encode_mouse_event(btn, 0, 0, true, mods, mode) {
                        pane.write_bytes(seq);
                    }
                } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
                    let seq = if up {
                        if mode.contains(TermMode::APP_CURSOR) { "\x1bOA" } else { "\x1b[A" }
                    } else if mode.contains(TermMode::APP_CURSOR) {
                        "\x1bOB"
                    } else {
                        "\x1b[B"
                    };
                    for _ in 0..lines {
                        pane.write_str(seq);
                    }
                } else {
                    pane.scroll(Scroll::Delta(if up { lines } else { -lines }));
                    app.arm_scrollbar_fade();
                }
            }
            app.render_if_needed(true);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            let mods = Modifiers::from_os();
            app.suppress_next_char = false;

            // Escape closes overlays first
            if vk == VK_ESCAPE.0 {
                if app.busy_confirm.is_some() {
                    app.busy_confirm = None;
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                if app.profile_menu_open {
                    app.close_menus();
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                if app.search_open {
                    app.close_search();
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
            }

            // App shortcuts always work (including Ctrl+Shift+F while search is open)
            if let Some(sc) = input::match_shortcut(vk, mods) {
                app.handle_shortcut(sc);
                // Only suppress WM_CHAR for printable-key shortcuts (never nav/control keys)
                if (0x30..=0x5A).contains(&vk) || matches!(vk, 0xBB | 0xBD | 0x6B | 0x6D) {
                    app.suppress_next_char = true;
                }
                app.render_if_needed(true);
                return LRESULT(0);
            }

            // Route typing to Search bar when open
            if app.search_open {
                if vk == VK_BACK.0 {
                    if mods.ctrl {
                        app.search_query.clear();
                    } else {
                        app.search_query.pop();
                    }
                    app.rerun_search();
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                if vk == VK_RETURN.0 {
                    let forward = !mods.shift;
                    if let Some(p) = app.active_pane_mut() {
                        p.step_search(forward);
                    }
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                return LRESULT(0);
            }

            // Encode special VT/xterm/CSI-u keys straight to active PTY
            let mode = app
                .active_pane()
                .map(|p| p.term_mode())
                .unwrap_or_else(TermMode::empty);
            if let Some(bytes) = input::encode_keydown(vk, mods, mode) {
                if let Some(pane) = app.active_pane_mut() {
                    pane.scroll_to_bottom();
                    pane.clear_selection();
                    pane.write_bytes(bytes);
                }
                app.reset_cursor_breathe();
                // Only suppress printable WM_CHAR when Ctrl/Alt modified a printable key
                if (mods.ctrl || mods.alt) && !matches!(vk, 0x08 | 0x09 | 0x0D | 0x1B) {
                    if (0x20..=0x5A).contains(&vk) || (0xBA..=0xDF).contains(&vk) {
                        app.suppress_next_char = true;
                    }
                }
                return LRESULT(0);
            }

            if msg == WM_SYSKEYDOWN {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if app.suppress_next_char {
                app.suppress_next_char = false;
                return LRESULT(0);
            }
            let code = wparam.0 as u32;
            // Ignore control chars already handled by WM_KEYDOWN
            if code < 0x20 || code == 0x7F {
                app.high_surrogate = None;
                return LRESULT(0);
            }
            // Full UTF-16 surrogate pair assembly (emojis, Win+. picker, supplementary CJK!)
            let resolved_char = if (0xD800..=0xDBFF).contains(&code) {
                app.high_surrogate = Some(code as u16);
                return LRESULT(0);
            } else if (0xDC00..=0xDFFF).contains(&code) {
                if let Some(hi) = app.high_surrogate.take() {
                    let pair = [hi, code as u16];
                    char::decode_utf16(pair).next().and_then(|r| r.ok())
                } else {
                    None
                }
            } else {
                app.high_surrogate = None;
                char::from_u32(code)
            };
            if let Some(ch) = resolved_char {
                if app.search_open {
                    app.search_query.push(ch);
                    app.rerun_search();
                    app.render_if_needed(true);
                    return LRESULT(0);
                }
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                if let Some(pane) = app.active_pane_mut() {
                    pane.scroll_to_bottom();
                    pane.clear_selection();
                    pane.write_bytes(s.as_bytes().to_vec());
                }
                app.reset_cursor_breathe();
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut std::ffi::c_void);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            let shell_name = app
                .active_pane()
                .map(|p| p.shell.clone())
                .unwrap_or_else(|| "git-bash".into());
            let mut quoted = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                    let path_str = std::ffi::OsString::from_wide(&buf[..got as usize])
                        .to_string_lossy()
                        .into_owned();
                    quoted.push(shell::format_shell_quoted_path(&path_str, &shell_name));
                }
            }
            DragFinish(hdrop);
            if !quoted.is_empty() {
                if let Some(pane) = app.active_pane_mut() {
                    let text = format!("{} ", quoted.join(" "));
                    pane.write_str(&text);
                }
                app.render_if_needed(true);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            app.shutdown_all();
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_CURSOR_BREATHE);
            let _ = KillTimer(Some(hwnd), TIMER_SCROLLBAR_FADE);
            let _ = KillTimer(Some(hwnd), TIMER_FRAME_PACE);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn main() {
    let launch_args = config::parse_launch_args();
    if launch_args.install_context_menu {
        let _ = config::set_explorer_context_menu(true);
        return;
    }
    if launch_args.uninstall_context_menu {
        let _ = config::set_explorer_context_menu(false);
        return;
    }
    if let Some(ref raw_name) = launch_args.set_prompt_name {
        if let Some(home_dir) = shell::home_dir() {
            let mut cfg = config::load_or_create_config(&home_dir);
            cfg.prompt_name = config::sanitize_prompt_name(raw_name);
            let _ = config::save_config(&home_dir, &cfg);
        }
        return;
    }

    // Eagerly resolve modern bundled ConPTY + OpenConsole before spawning anything
    let _ = conpty_backend::init_conpty(None);

    let home_dir = shell::home_dir();
    let cfg = home_dir
        .as_deref()
        .map(config::load_or_create_config)
        .unwrap_or_default();

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide_null("SpecTermNativeWindowClass");
        let title_name = wide_null("SpecTerm");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            hIcon: LoadIconW(Some(hinstance.into()), PCWSTR(1 as *const u16)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        // Compute centered 850x510 DIPs initial window geometry on the primary/cursor monitor
        let mut cur_pt = POINT::default();
        let _ = GetCursorPos(&mut cur_pt);
        let mon = MonitorFromPoint(cur_pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let work = mi.rcWork;

        // Use primary monitor DPI (96 default, refreshed immediately after CreateWindowExW)
        let init_w = DEFAULT_WIN_W as i32;
        let init_h = DEFAULT_WIN_H as i32;
        let x = work.left + ((work.right - work.left) - init_w) / 2;
        let y = work.top + ((work.bottom - work.top) - init_h) / 2;

        // Frameless WS_POPUP + WS_THICKFRAME (snap/resize) + WS_EX_NOREDIRECTIONBITMAP (DirectComposition alpha!)
        let style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU;
        let ex_style = WS_EX_NOREDIRECTIONBITMAP | WS_EX_ACCEPTFILES;

        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_name.as_ptr()),
            style,
            x,
            y,
            init_w,
            init_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("CreateWindowExW failed");

        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        if (dpi - 96.0).abs() > 0.5 {
            let scaled_w = (DEFAULT_WIN_W * dpi / 96.0).round() as i32;
            let scaled_h = (DEFAULT_WIN_H * dpi / 96.0).round() as i32;
            let sx = work.left + ((work.right - work.left) - scaled_w) / 2;
            let sy = work.top + ((work.bottom - work.top) - scaled_h) / 2;
            let _ = SetWindowPos(
                hwnd,
                None,
                sx,
                sy,
                scaled_w,
                scaled_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        DragAcceptFiles(hwnd, true);
        // Disable stock Windows fade-minimize only when a custom GPU effect is active (None uses default Windows transition)
        genie::set_dwm_transitions_disabled(hwnd, cfg.minimize_effect != "none");

        let wake = Arc::new(WakeNotifier::new(WM_APP_WAKE));
        wake.set_hwnd(hwnd.0 as isize);

        let app = Box::new(
            AppState::new(
                hwnd,
                DEFAULT_WIN_W,
                DEFAULT_WIN_H,
                dpi,
                cfg,
                home_dir,
                wake,
                &launch_args,
            )
            .expect("Failed to initialize SpecTerm GPU renderer"),
        );

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);

        // Initial GPU paint BEFORE showing so the very first visible frame is crisp smoky glass!
        (*app_ptr).render_if_needed(true);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        (*app_ptr).update_focus_timers();

        // Standard 0%-idle-CPU Win32 message loop
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let mut boxed = Box::from_raw(app_ptr);
        boxed.shutdown_all();
    }
}
