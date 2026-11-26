//! Smart Native Resize & Reflow Engine for SpecTerm.
//!
//! Eliminates the 4 classic Windows ConPTY + Bash/Readline + `alacritty_terminal` resize glitches
//! WITHOUT zooming out fonts:
//! 1. **Zero Readline Prompt Duplication / Symbol Erasure**: Tracks GNU Readline's pre-resize
//!    vertical cursor offset (`old_v_pos`) and aligns the grid cursor before `ResizePseudoConsole`
//!    so `SIGWINCH` redraws NEVER duplicate `┗━$ <cmd>` on shrink and NEVER overwrite `┏━◤SPECTRE`
//!    on widen.
//! 2. **Smart `ls` Table Re-Columnization**: Captures interactive multi-column `ls -C` blocks
//!    (`OSC 1337;LsStart` .. `LsEnd`), preserves spaces inside filenames (`"3D Objects"`,
//!    `"My Documents"`) and exact ANSI colors, and dynamically re-layouts them into crisp GNU
//!    `ls -C` columns on EVERY resize (shrink or widen — zero mid-word `Video`/`s` splits!).
//! 3. **Dynamic `┏━◤SPECTRE` Header Reflow**: Re-truncates / re-expands SpecTerm symbol headers
//!    to always fit cleanly on 1 single line (`┏━` always aligned directly over `┗━$`).
//! 4. **Zero Premature Scroll-Off**: Trims trailing blank bottom rows before reflowing so
//!    shrinking a fresh window NEVER shoves Row 0 (`┏━◤SPECTRE`) off the top into scrollback!

use crate::session::{GridSize, SpectreEventProxy};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

pub const MAX_TRACKED_LS_BLOCKS: usize = 16;
pub const MAX_TRACKED_HEADERS: usize = 64;
pub const MAX_LS_CAPTURE_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone)]
pub struct HeaderRecord {
    pub is_root: bool,
    pub prompt_host: String,
    pub display_path: String,
}

#[derive(Debug, Clone)]
pub struct LsItem {
    pub cells: Vec<Cell>,
    pub width: usize,
}

#[derive(Debug, Clone)]
pub struct LsBlock {
    pub items: Vec<LsItem>,
    /// Current logical (unwrapped) trimmed plain-text lines representing this block in the grid.
    pub rendered_lines: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct SmartReflowOutcome {
    pub old_v_pos: usize,
    pub input_start_row: usize,
    pub input_end_row: usize,
    pub is_bash_prompt: bool,
}

/// Convert a Windows path (e.g. `C:/Users/alice/Documents/SpecTerm`) into a Bash-style `~/...`
/// display path matching `.spectre_rc`'s `$PWD` shortening.
pub fn format_display_path(win_path: &str, home_dir: Option<&std::path::Path>) -> String {
    let norm = win_path.trim().replace('\\', "/");
    let norm = if norm.len() > 3 && norm.ends_with('/') {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    };
    if let Some(home) = home_dir {
        let home_str = home.to_string_lossy().replace('\\', "/");
        let home_trim = home_str.trim_end_matches('/');
        if norm.eq_ignore_ascii_case(home_trim) {
            return "~".to_string();
        }
        if norm.len() > home_trim.len()
            && norm[..home_trim.len()].eq_ignore_ascii_case(home_trim)
            && norm.as_bytes()[home_trim.len()] == b'/'
        {
            return format!("~{}", &norm[home_trim.len()..]);
        }
    }
    norm
}

#[inline]
fn char_display_width(c: char) -> usize {
    if c.is_ascii() {
        1
    } else {
        c.width().unwrap_or(1).max(1)
    }
}

fn push_styled_str(out: &mut Vec<Cell>, s: &str, fg: Color, flags: Flags) {
    for ch in s.chars() {
        let w = char_display_width(ch);
        let mut cell = Cell::default();
        cell.c = ch;
        cell.fg = fg;
        cell.bg = Color::Named(NamedColor::Background);
        cell.flags = if w == 2 {
            flags | Flags::WIDE_CHAR
        } else {
            flags
        };
        out.push(cell);
        if w == 2 {
            let mut sp = Cell::default();
            sp.c = ' ';
            sp.fg = fg;
            sp.bg = Color::Named(NamedColor::Background);
            sp.flags = Flags::WIDE_CHAR_SPACER;
            out.push(sp);
        }
    }
}

/// Render a SpecTerm stealth-fighter header (`┏━◤SPECTRE...`) tailored to fit strictly within
/// `target_cols` on a single crisp line (matching `.spectre_rc`'s exact colors & truncation).
pub fn format_header_cells(rec: &HeaderRecord, target_cols: usize) -> Vec<Cell> {
    let (prompt_user, main_color, pipe_color) = if rec.is_root {
        (
            "ROOT",
            Color::Spec(Rgb { r: 193, g: 19, b: 18 }),
            Color::Spec(Rgb { r: 160, g: 15, b: 15 }),
        )
    } else {
        (
            "User",
            Color::Spec(Rgb { r: 91, g: 133, b: 170 }),
            Color::Spec(Rgb { r: 71, g: 106, b: 138 }),
        )
    };
    let path_color = Color::Named(NamedColor::White);
    let path_flags = Flags::BOLD;

    let mut w = rec.display_path.clone();
    if w.is_empty() {
        w = "~".to_string();
    }

    let full_overhead = 19 + prompt_user.chars().count() + rec.prompt_host.chars().count();
    let mut cells = Vec::with_capacity(target_cols.min(128));

    if target_cols < 44 || target_cols <= full_overhead + 4 {
        let mut leaf = w
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or(&w)
            .to_string();
        if leaf.is_empty() {
            leaf = w.clone();
        }
        // `┏━◤SPECTRE─(` + leaf + `)` => 13 fixed cols
        let max_leaf = target_cols.saturating_sub(14).max(3);
        let leaf_chars: Vec<char> = leaf.chars().collect();
        if leaf_chars.len() > max_leaf {
            let take = max_leaf.saturating_sub(1);
            leaf = leaf_chars[..take].iter().collect::<String>() + "…";
        }
        push_styled_str(&mut cells, "┏━◤", pipe_color, Flags::empty());
        push_styled_str(&mut cells, "SPECTRE", main_color, Flags::empty());
        push_styled_str(&mut cells, "─(", pipe_color, Flags::empty());
        push_styled_str(&mut cells, &leaf, path_color, path_flags);
        push_styled_str(&mut cells, ")", pipe_color, Flags::empty());
    } else {
        let avail = target_cols.saturating_sub(full_overhead);
        let w_len = w.chars().count();
        if w_len > avail {
            let leaf = w.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&w);
            let leaf_len = leaf.chars().count();
            if w.starts_with("~/") && leaf_len + 4 <= avail {
                w = format!("~/…/{leaf}");
            } else if leaf_len + 2 <= avail {
                w = format!("…/{leaf}");
            } else if avail > 2 {
                let chars: Vec<char> = w.chars().collect();
                let keep = avail - 1;
                let start = chars.len().saturating_sub(keep);
                w = format!("…{}", chars[start..].iter().collect::<String>());
            } else {
                w = "…".to_string();
            }
        }
        push_styled_str(&mut cells, "┏━◤", pipe_color, Flags::empty());
        push_styled_str(&mut cells, "SPECTRE", main_color, Flags::empty());
        push_styled_str(&mut cells, "◀─⟨", pipe_color, Flags::empty());
        push_styled_str(
            &mut cells,
            &format!("{prompt_user}Ⓢ{}", rec.prompt_host),
            main_color,
            Flags::empty(),
        );
        push_styled_str(&mut cells, "⟩─(", pipe_color, Flags::empty());
        push_styled_str(&mut cells, &w, path_color, path_flags);
        push_styled_str(&mut cells, ")", pipe_color, Flags::empty());
    }

    // Hard safety guard: never exceed `target_cols` so a header NEVER wraps onto 2 rows
    if cells.len() > target_cols {
        cells.truncate(target_cols);
        if let Some(last) = cells.last_mut() {
            if last.flags.contains(Flags::WIDE_CHAR) {
                *last = Cell::default();
            }
        }
    }
    cells
}

/// Fallback parser to reconstruct a `HeaderRecord` directly from a grid line when an older
/// header scrolled past `MAX_TRACKED_HEADERS`.
fn parse_header_from_text(line_text: &str) -> Option<HeaderRecord> {
    if !line_text.starts_with("┏━◤SPECTRE") {
        return None;
    }
    let open = line_text.rfind('(')?;
    let close = line_text.rfind(')')?;
    if close <= open {
        return None;
    }
    let path = line_text[open + 1..close].to_string();
    let (is_root, host) = if let Some(idx) = line_text.find("ROOTⓈ") {
        let after = &line_text[idx + "ROOTⓈ".len()..];
        let end = after.find('⟩').unwrap_or(after.len());
        (true, after[..end].to_string())
    } else if let Some(idx) = line_text.find("UserⓈ") {
        let after = &line_text[idx + "UserⓈ".len()..];
        let end = after.find('⟩').unwrap_or(after.len());
        (false, after[..end].to_string())
    } else {
        (false, "VECNA".to_string())
    };
    Some(HeaderRecord {
        is_root,
        prompt_host: host,
        display_path: path,
    })
}

fn apply_sgr_params(params: &[u16], fg: &mut Color, bg: &mut Color, flags: &mut Flags) {
    if params.is_empty() {
        *fg = Color::Named(NamedColor::Foreground);
        *bg = Color::Named(NamedColor::Background);
        *flags = Flags::empty();
        return;
    }
    let mut i = 0usize;
    while i < params.len() {
        match params[i] {
            0 => {
                *fg = Color::Named(NamedColor::Foreground);
                *bg = Color::Named(NamedColor::Background);
                *flags = Flags::empty();
            }
            1 => flags.insert(Flags::BOLD),
            2 => flags.insert(Flags::DIM),
            3 => flags.insert(Flags::ITALIC),
            4 => flags.insert(Flags::UNDERLINE),
            7 => flags.insert(Flags::INVERSE),
            22 => flags.remove(Flags::BOLD | Flags::DIM),
            23 => flags.remove(Flags::ITALIC),
            24 => flags.remove(Flags::UNDERLINE),
            27 => flags.remove(Flags::INVERSE),
            30 => *fg = Color::Named(NamedColor::Black),
            31 => *fg = Color::Named(NamedColor::Red),
            32 => *fg = Color::Named(NamedColor::Green),
            33 => *fg = Color::Named(NamedColor::Yellow),
            34 => *fg = Color::Named(NamedColor::Blue),
            35 => *fg = Color::Named(NamedColor::Magenta),
            36 => *fg = Color::Named(NamedColor::Cyan),
            37 => *fg = Color::Named(NamedColor::White),
            39 => *fg = Color::Named(NamedColor::Foreground),
            40 => *bg = Color::Named(NamedColor::Black),
            41 => *bg = Color::Named(NamedColor::Red),
            42 => *bg = Color::Named(NamedColor::Green),
            43 => *bg = Color::Named(NamedColor::Yellow),
            44 => *bg = Color::Named(NamedColor::Blue),
            45 => *bg = Color::Named(NamedColor::Magenta),
            46 => *bg = Color::Named(NamedColor::Cyan),
            47 => *bg = Color::Named(NamedColor::White),
            49 => *bg = Color::Named(NamedColor::Background),
            90 => *fg = Color::Named(NamedColor::BrightBlack),
            91 => *fg = Color::Named(NamedColor::BrightRed),
            92 => *fg = Color::Named(NamedColor::BrightGreen),
            93 => *fg = Color::Named(NamedColor::BrightYellow),
            94 => *fg = Color::Named(NamedColor::BrightBlue),
            95 => *fg = Color::Named(NamedColor::BrightMagenta),
            96 => *fg = Color::Named(NamedColor::BrightCyan),
            97 => *fg = Color::Named(NamedColor::BrightWhite),
            100 => *bg = Color::Named(NamedColor::BrightBlack),
            101 => *bg = Color::Named(NamedColor::BrightRed),
            102 => *bg = Color::Named(NamedColor::BrightGreen),
            103 => *bg = Color::Named(NamedColor::BrightYellow),
            104 => *bg = Color::Named(NamedColor::BrightBlue),
            105 => *bg = Color::Named(NamedColor::BrightMagenta),
            106 => *bg = Color::Named(NamedColor::BrightCyan),
            107 => *bg = Color::Named(NamedColor::BrightWhite),
            38 => {
                if i + 2 < params.len() && params[i + 1] == 5 {
                    *fg = Color::Indexed(params[i + 2].min(255) as u8);
                    i += 2;
                } else if i + 4 < params.len() && params[i + 1] == 2 {
                    *fg = Color::Spec(Rgb {
                        r: params[i + 2].min(255) as u8,
                        g: params[i + 3].min(255) as u8,
                        b: params[i + 4].min(255) as u8,
                    });
                    i += 4;
                }
            }
            48 => {
                if i + 2 < params.len() && params[i + 1] == 5 {
                    *bg = Color::Indexed(params[i + 2].min(255) as u8);
                    i += 2;
                } else if i + 4 < params.len() && params[i + 1] == 2 {
                    *bg = Color::Spec(Rgb {
                        r: params[i + 2].min(255) as u8,
                        g: params[i + 3].min(255) as u8,
                        b: params[i + 4].min(255) as u8,
                    });
                    i += 4;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn trim_trailing_default_spaces(cells: &mut Vec<Cell>) {
    while let Some(last) = cells.last() {
        if last.c == ' '
            && last.bg == Color::Named(NamedColor::Background)
            && !last.flags.intersects(Flags::INVERSE | Flags::WIDE_CHAR_SPACER)
        {
            cells.pop();
        } else {
            break;
        }
    }
}

fn plain_trimmed_text(cells: &[Cell]) -> String {
    let mut s = String::with_capacity(cells.len());
    for c in cells {
        if c.flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        s.push(c.c);
    }
    s.trim_end().to_string()
}

/// Parse raw ANSI output captured between `OSC 1337;LsStart` and `OSC 1337;LsEnd` into a
/// structured `LsBlock` with exact per-entry colors and preserved spaces inside filenames.
pub fn parse_ls_output(raw: &[u8]) -> Option<LsBlock> {
    if raw.is_empty() || raw.len() > MAX_LS_CAPTURE_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(raw);
    let bytes = text.as_bytes();

    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut cur_row: Vec<Cell> = Vec::new();
    let mut fg = Color::Named(NamedColor::Foreground);
    let mut bg = Color::Named(NamedColor::Background);
    let mut flags = Flags::empty();

    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI sequence
                let mut j = i + 2;
                while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() {
                    if bytes[j] == b'm' {
                        let param_str = &text[i + 2..j];
                        let params: Vec<u16> = if param_str.is_empty() {
                            Vec::new()
                        } else {
                            param_str
                                .split(';')
                                .map(|s| s.parse::<u16>().unwrap_or(0))
                                .collect()
                        };
                        apply_sgr_params(&params, &mut fg, &mut bg, &mut flags);
                    }
                    i = j + 1;
                    continue;
                }
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // Skip any nested OSC
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'\r' {
            i += 1;
            continue;
        }
        if bytes[i] == b'\n' {
            trim_trailing_default_spaces(&mut cur_row);
            rows.push(std::mem::take(&mut cur_row));
            i += 1;
            continue;
        }
        // Decode one UTF-8 char
        let ch = text[i..].chars().next()?;
        let ch_len = ch.len_utf8();
        i += ch_len;
        if ch.is_control() {
            continue;
        }
        let w = char_display_width(ch);
        let mut cell = Cell::default();
        cell.c = ch;
        cell.fg = fg;
        cell.bg = bg;
        cell.flags = if w == 2 {
            flags | Flags::WIDE_CHAR
        } else {
            flags
        };
        cur_row.push(cell);
        if w == 2 {
            let mut sp = Cell::default();
            sp.c = ' ';
            sp.fg = fg;
            sp.bg = bg;
            sp.flags = Flags::WIDE_CHAR_SPACER;
            cur_row.push(sp);
        }
    }
    if !cur_row.is_empty() {
        trim_trailing_default_spaces(&mut cur_row);
        if !cur_row.is_empty() {
            rows.push(cur_row);
        }
    }

    // Trim any empty trailing lines
    while rows.last().map(|r| r.is_empty()).unwrap_or(false) {
        rows.pop();
    }
    if rows.is_empty() {
        return None;
    }
    // Multi-directory listings (`ls a b`) have blank separator rows and `dir:` headers; skip safely
    if rows.iter().any(|r| r.is_empty()) {
        return None;
    }

    let rendered_lines: Vec<String> = rows.iter().map(|r| plain_trimmed_text(r)).collect();
    if rendered_lines
        .first()
        .map(|s| s.starts_with("ls:") || s.starts_with("total "))
        .unwrap_or(false)
    {
        return None;
    }

    let max_w = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if max_w == 0 {
        return None;
    }

    // A column index `x` is blank across ALL rows if every row either ends before `x`
    // or has an unstyled space at `x`.
    let is_blank_col = |x: usize| -> bool {
        rows.iter().all(|r| match r.get(x) {
            None => true,
            Some(c) => {
                c.c == ' '
                    && c.bg == Color::Named(NamedColor::Background)
                    && !c.flags.intersects(Flags::INVERSE | Flags::WIDE_CHAR_SPACER)
            }
        })
    };

    // GNU `ls -C` ALWAYS separates adjacent columns with at least 2 blank spaces.
    let mut is_gutter = vec![false; max_w];
    let mut x = 0usize;
    while x < max_w {
        if is_blank_col(x) {
            let start = x;
            while x < max_w && is_blank_col(x) {
                x += 1;
            }
            if x - start >= 2 {
                for g in &mut is_gutter[start..x] {
                    *g = true;
                }
            }
        } else {
            x += 1;
        }
    }

    // Extract contiguous non-gutter column spans `[start..end)`
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut c = 0usize;
    while c < max_w {
        if is_gutter[c] {
            c += 1;
            continue;
        }
        let start = c;
        while c < max_w && !is_gutter[c] {
            c += 1;
        }
        spans.push((start, c));
    }

    // Read column-by-column, top-to-bottom to recover the exact sorted `ls` entry list
    let mut items: Vec<LsItem> = Vec::new();
    for (s, e) in spans {
        for r in &rows {
            if s >= r.len() {
                continue;
            }
            let end = e.min(r.len());
            let mut slice = r[s..end].to_vec();
            trim_trailing_default_spaces(&mut slice);
            // Also trim leading unstyled spaces if any
            let lead = slice
                .iter()
                .take_while(|cell| {
                    cell.c == ' '
                        && cell.bg == Color::Named(NamedColor::Background)
                        && !cell.flags.intersects(Flags::INVERSE)
                })
                .count();
            if lead > 0 {
                slice.drain(0..lead);
            }
            if !slice.is_empty() {
                let width = slice.len();
                items.push(LsItem {
                    cells: slice,
                    width,
                });
            }
        }
    }

    if items.len() < 2 {
        return None;
    }

    Some(LsBlock {
        items,
        rendered_lines,
    })
}

/// Lay out an `LsBlock` into exact optimal GNU `ls -C` vertical columns for `target_cols`.
/// Returns `(logical_styled_rows, logical_plain_trimmed_lines)`.
pub fn format_ls_block_for_width(
    block: &LsBlock,
    target_cols: usize,
) -> (Vec<Vec<Cell>>, Vec<String>) {
    let n = block.items.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }

    // Find the smallest `num_rows` (1..=n) whose vertical-column table fits inside `target_cols`
    let mut best_rows = n;
    let mut best_col_widths = vec![block.items.iter().map(|it| it.width).max().unwrap_or(1)];

    for num_rows in 1..=n {
        let num_cols = (n + num_rows - 1) / num_rows;
        let mut col_widths = vec![0usize; num_cols];
        for col_idx in 0..num_cols {
            let start = col_idx * num_rows;
            let end = (start + num_rows).min(n);
            let mut w = 0usize;
            for item in &block.items[start..end] {
                if item.width > w {
                    w = item.width;
                }
            }
            col_widths[col_idx] = w;
        }
        let total_w: usize = col_widths.iter().sum::<usize>() + 2 * num_cols.saturating_sub(1);
        if total_w <= target_cols || num_cols == 1 {
            best_rows = num_rows;
            best_col_widths = col_widths;
            break;
        }
    }

    let num_cols = best_col_widths.len();
    let mut logical_rows: Vec<Vec<Cell>> = Vec::with_capacity(best_rows);
    let mut plain_lines: Vec<String> = Vec::with_capacity(best_rows);

    for r in 0..best_rows {
        let mut line_cells: Vec<Cell> = Vec::with_capacity(target_cols.min(256));
        // Find the last populated column on this row so we emit zero trailing spaces
        let mut last_col = None;
        for c in (0..num_cols).rev() {
            if c * best_rows + r < n {
                last_col = Some(c);
                break;
            }
        }
        if let Some(last_c) = last_col {
            for c in 0..=last_c {
                let idx = c * best_rows + r;
                if let Some(item) = block.items.get(idx) {
                    line_cells.extend(item.cells.iter().cloned());
                    if c < last_c {
                        let pad = best_col_widths[c].saturating_sub(item.width) + 2;
                        for _ in 0..pad {
                            line_cells.push(Cell::default());
                        }
                    }
                }
            }
        }
        plain_lines.push(plain_trimmed_text(&line_cells));
        logical_rows.push(line_cells);
    }

    (logical_rows, plain_lines)
}

#[derive(Debug, Clone)]
struct LogicalLine {
    cells: Vec<Cell>,
    /// Lazily populated only for tail lines when `ls_blocks` exist or header lines (`┏...`)
    plain: Option<String>,
    is_header_candidate: bool,
    is_cursor_line: bool,
    cursor_offset: usize,
}

fn wrap_cells_to_width(
    cells: &[Cell],
    cols: usize,
    is_cursor_line: bool,
    cursor_offset: usize,
    out_rows: &mut Vec<Vec<Cell>>,
    cursor_out: &mut Option<(usize, usize, bool)>,
    input_span: &mut Option<(usize, usize)>,
) {
    let start_row = out_rows.len();

    // Trim trailing empty default cells, preserving at least up to `cursor_offset` on cursor line
    let mut len = cells.len();
    let min_len = if is_cursor_line {
        cursor_offset.min(cells.len())
    } else {
        0
    };
    while len > min_len {
        let c = &cells[len - 1];
        if c.c == ' '
            && c.bg == Color::Named(NamedColor::Background)
            && c.flags.is_empty()
            && c.extra.is_none()
        {
            len -= 1;
        } else {
            break;
        }
    }

    if len == 0 {
        out_rows.push(Vec::new());
        if is_cursor_line {
            *cursor_out = Some((start_row, 0, false));
            *input_span = Some((start_row, start_row));
        }
        return;
    }

    let mut row: Vec<Cell> = Vec::with_capacity(cols.min(len));
    let mut idx = 0usize;
    let mut cur_found = false;

    while idx < len {
        let cell = &cells[idx];
        // Skip old leading spacer artifacts from previous wraps
        if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            if is_cursor_line && !cur_found && idx == cursor_offset {
                *cursor_out = Some((out_rows.len(), row.len().min(cols.saturating_sub(1)), false));
                cur_found = true;
            }
            idx += 1;
            continue;
        }

        let is_wide = cell.flags.contains(Flags::WIDE_CHAR)
            && idx + 1 < len
            && cells[idx + 1].flags.contains(Flags::WIDE_CHAR_SPACER);

        if is_wide {
            if row.len() + 2 > cols {
                if row.len() + 1 == cols {
                    let mut lead = Cell::default();
                    lead.flags.insert(Flags::LEADING_WIDE_CHAR_SPACER | Flags::WRAPLINE);
                    row.push(lead);
                } else if let Some(last) = row.last_mut() {
                    last.flags.insert(Flags::WRAPLINE);
                }
                out_rows.push(std::mem::take(&mut row));
            }
            if is_cursor_line && !cur_found && (idx == cursor_offset || idx + 1 == cursor_offset) {
                *cursor_out = Some((out_rows.len(), row.len(), false));
                cur_found = true;
            }
            let mut c0 = cell.clone();
            c0.flags.remove(Flags::WRAPLINE);
            let mut c1 = cells[idx + 1].clone();
            c1.flags.remove(Flags::WRAPLINE);
            row.push(c0);
            row.push(c1);
            idx += 2;
        } else {
            if row.len() >= cols {
                if let Some(last) = row.last_mut() {
                    last.flags.insert(Flags::WRAPLINE);
                }
                out_rows.push(std::mem::take(&mut row));
            }
            if is_cursor_line && !cur_found && idx == cursor_offset {
                *cursor_out = Some((out_rows.len(), row.len(), false));
                cur_found = true;
            }
            let mut c0 = cell.clone();
            c0.flags.remove(Flags::WRAPLINE);
            row.push(c0);
            idx += 1;
        }
    }

    if is_cursor_line && !cur_found {
        if row.len() >= cols {
            *cursor_out = Some((out_rows.len(), cols.saturating_sub(1), true));
        } else {
            *cursor_out = Some((out_rows.len(), row.len(), false));
        }
    }

    out_rows.push(row);
    let end_row = out_rows.len().saturating_sub(1);
    if is_cursor_line {
        *input_span = Some((start_row, end_row));
    }
}

/// Measure how many `WRAPLINE`-connected continuation rows lie above the cursor on the active
/// logical line (matches GNU Readline's `_rl_last_v_pos`).
pub fn measure_cursor_v_pos(term: &Term<SpectreEventProxy>) -> (usize, bool) {
    let grid = term.grid();
    let cols = grid.columns();
    if cols == 0 {
        return (0, false);
    }
    let cur_line = grid.cursor.point.line;
    let top = -(grid.history_size() as i32);
    let mut v_pos = 0usize;
    let mut line = cur_line;
    while line.0 > top {
        let prev = Line(line.0 - 1);
        if grid[prev][Column(cols - 1)].flags.contains(Flags::WRAPLINE) {
            v_pos += 1;
            line = prev;
        } else {
            break;
        }
    }
    let row0 = &grid[line];
    let is_prompt = (row0[Column(0)].c == '┗' && cols > 1 && row0[Column(1)].c == '━')
        || (row0[Column(0)].c == '-' && cols > 2 && row0[Column(1)].c == '-' && row0[Column(2)].c == '$');
    (v_pos, is_prompt)
}

/// Smartly reflow the primary terminal grid to `(new_rows, new_cols)`:
/// - Re-layouts captured `LsBlock`s into crisp aligned GNU `ls -C` columns
/// - Re-truncates / re-expands `┏━◤SPECTRE` symbol headers to fit on 1 line
/// - Wraps normal text cleanly without pushing Row 0 off the top of an almost-empty window
pub fn smart_reflow_primary_grid(
    term: &mut Term<SpectreEventProxy>,
    new_rows: usize,
    new_cols: usize,
    ls_blocks: &mut VecDeque<LsBlock>,
    headers: &[HeaderRecord],
) -> SmartReflowOutcome {
    let (old_v_pos, is_bash_prompt) = measure_cursor_v_pos(term);

    let (logical_lines, old_display_offset, saved_template) = {
        let grid = term.grid();
        let old_cols = grid.columns();
        let old_lines = grid.screen_lines();
        let hist = grid.history_size();
        let cur_pt = grid.cursor.point;
        let cur_needs_wrap = grid.cursor.input_needs_wrap;
        let top = -(hist as i32);

        // Find last non-empty visible row (at least `cur_pt.line`) so trailing blank rows at the
        // bottom of the viewport NEVER shove Row 0 into scrollback when shrinking!
        let mut last_used = cur_pt.line.0.max(0);
        for r in (last_used + 1..old_lines as i32).rev() {
            let row = &grid[Line(r)];
            let has_content = (0..old_cols).any(|c| {
                let cell = &row[Column(c)];
                cell.c != ' ' || cell.bg != Color::Named(NamedColor::Background) || !cell.flags.is_empty()
            });
            if has_content {
                last_used = r;
                break;
            }
        }

        // Extract joined logical lines from `top ..= last_used`, trimming empty trailing spaces
        // on non-wrapped rows to avoid cloning ~65% blank cells on huge scrollbacks!
        let est_lines = (last_used - top + 1).max(0) as usize;
        let mut logicals: Vec<LogicalLine> = Vec::with_capacity(est_lines);
        let mut r = top;
        while r <= last_used {
            let mut cells: Vec<Cell> = Vec::new();
            let mut is_cur = false;
            let mut cur_off = 0usize;

            loop {
                let row = &grid[Line(r)];
                let on_cur = r == cur_pt.line.0;
                if on_cur {
                    is_cur = true;
                    cur_off = cells.len() + cur_pt.column.0 + usize::from(cur_needs_wrap);
                }
                let wrapped = old_cols > 0
                    && row[Column(old_cols - 1)].flags.contains(Flags::WRAPLINE)
                    && r < last_used;

                let copy_end = if wrapped {
                    old_cols
                } else {
                    let min_keep = if on_cur {
                        (cur_pt.column.0 + usize::from(cur_needs_wrap)).min(old_cols)
                    } else {
                        0
                    };
                    let mut end = old_cols;
                    while end > min_keep {
                        let c = &row[Column(end - 1)];
                        if c.c == ' '
                            && c.bg == Color::Named(NamedColor::Background)
                            && c.flags.is_empty()
                            && c.extra.is_none()
                        {
                            end -= 1;
                        } else {
                            break;
                        }
                    }
                    end
                };

                cells.reserve(copy_end);
                for c in 0..copy_end {
                    let mut cell = row[Column(c)].clone();
                    if wrapped && c == old_cols - 1 {
                        cell.flags.remove(Flags::WRAPLINE);
                    }
                    cells.push(cell);
                }

                r += 1;
                if !wrapped {
                    break;
                }
            }

            let is_header_candidate = !is_cur
                && cells.len() >= 10
                && cells[0].c == '┏'
                && cells[1].c == '━'
                && cells[2].c == '◤';
            logicals.push(LogicalLine {
                cells,
                plain: None,
                is_header_candidate,
                is_cursor_line: is_cur,
                cursor_offset: cur_off,
            });
        }

        (logicals, grid.display_offset(), grid.cursor.template.clone())
    };

    // Populate `plain` ONLY for header candidates and the tail ~600 lines when `ls_blocks` exist
    let mut logical_lines = logical_lines;
    let ls_scan_start = if ls_blocks.is_empty() {
        logical_lines.len()
    } else {
        logical_lines.len().saturating_sub(600)
    };
    for (idx, ll) in logical_lines.iter_mut().enumerate() {
        if ll.is_header_candidate || idx >= ls_scan_start {
            ll.plain = Some(plain_trimmed_text(&ll.cells));
        }
    }

    // Match `HeaderRecord`s bottom-up to logical lines starting with `┏━◤SPECTRE`
    let mut header_indices: Vec<usize> = Vec::new();
    for (idx, ll) in logical_lines.iter().enumerate() {
        if ll.is_header_candidate
            && ll
                .plain
                .as_deref()
                .map(|p| p.starts_with("┏━◤SPECTRE"))
                .unwrap_or(false)
        {
            header_indices.push(idx);
        }
    }
    let mut header_map: Vec<Option<HeaderRecord>> = vec![None; logical_lines.len()];
    let mut h_rev = headers.iter().rev();
    for &idx in header_indices.iter().rev() {
        if let Some(rec) = h_rev.next() {
            header_map[idx] = Some(rec.clone());
        } else if let Some(parsed) = logical_lines[idx]
            .plain
            .as_deref()
            .and_then(parse_header_from_text)
        {
            header_map[idx] = Some(parsed);
        }
    }

    // Match tracked `LsBlock`s bottom-up against contiguous slices of tail `logical_lines`
    let mut ls_match_at: Vec<Option<usize>> = vec![None; logical_lines.len()];
    let mut used_logical = vec![false; logical_lines.len()];
    for b_idx in (0..ls_blocks.len()).rev() {
        let block = &ls_blocks[b_idx];
        let blen = block.rendered_lines.len();
        if blen == 0 || blen > logical_lines.len() {
            continue;
        }
        let max_start = logical_lines.len() - blen;
        if max_start < ls_scan_start {
            continue;
        }
        for start in (ls_scan_start..=max_start).rev() {
            if (start..start + blen).any(|k| used_logical[k] || logical_lines[k].is_cursor_line) {
                continue;
            }
            let all_match = (0..blen).all(|k| {
                logical_lines[start + k].plain.as_deref() == Some(block.rendered_lines[k].as_str())
            });
            if all_match {
                ls_match_at[start] = Some(b_idx);
                for u in &mut used_logical[start..start + blen] {
                    *u = true;
                }
                break;
            }
        }
    }

    // Build cleanly reflowed output rows for `new_cols`
    let mut out_rows: Vec<Vec<Cell>> = Vec::with_capacity(logical_lines.len() + 16);
    let mut cursor_out: Option<(usize, usize, bool)> = None;
    let mut input_span: Option<(usize, usize)> = None;

    let mut i = 0usize;
    while i < logical_lines.len() {
        if let Some(b_idx) = ls_match_at[i] {
            let old_len = ls_blocks[b_idx].rendered_lines.len();
            let (styled_rows, new_plain_lines) =
                format_ls_block_for_width(&ls_blocks[b_idx], new_cols);
            ls_blocks[b_idx].rendered_lines = new_plain_lines;
            for r_cells in styled_rows {
                wrap_cells_to_width(
                    &r_cells,
                    new_cols,
                    false,
                    0,
                    &mut out_rows,
                    &mut cursor_out,
                    &mut input_span,
                );
            }
            i += old_len;
            continue;
        }

        if let Some(ref rec) = header_map[i] {
            let hdr_cells = format_header_cells(rec, new_cols);
            out_rows.push(hdr_cells);
            i += 1;
            continue;
        }

        let ll = &logical_lines[i];
        wrap_cells_to_width(
            &ll.cells,
            new_cols,
            ll.is_cursor_line,
            ll.cursor_offset,
            &mut out_rows,
            &mut cursor_out,
            &mut input_span,
        );
        i += 1;
    }

    if out_rows.is_empty() {
        out_rows.push(Vec::new());
    }

    // Purge history BEFORE calling `term.resize(...)` so `alacritty_terminal` NEVER wastes ~45ms
    // reflowing 4,000+ history lines that we are immediately replacing with our smart reflow!
    term.grid_mut().clear_history();
    term.resize(GridSize {
        cols: new_cols,
        rows: new_rows,
    });

    // Populate the resized primary grid cleanly in O(N) time
    let grid = term.grid_mut();
    grid.reset::<Color>();

    let total = out_rows.len();
    let max_total = grid.total_lines().max(new_rows) + 50_000;
    let start_idx = total.saturating_sub(max_total);
    let slice = &out_rows[start_idx..];
    let slice_len = slice.len();

    let first_chunk = slice_len.min(new_rows);
    for r in 0..first_chunk {
        let dst = &mut grid[Line(r as i32)];
        for (c, cell) in slice[r].iter().take(new_cols).enumerate() {
            dst[Column(c)] = cell.clone();
        }
    }

    let mut written = first_chunk;
    let scroll_region = Line(0)..Line(new_rows as i32);
    while written < slice_len {
        let step = (slice_len - written).min(new_rows);
        grid.scroll_up::<Color>(&scroll_region, step);
        let dst_start = new_rows - step;
        for offset in 0..step {
            let dst = &mut grid[Line((dst_start + offset) as i32)];
            for (c, cell) in slice[written + offset].iter().take(new_cols).enumerate() {
                dst[Column(c)] = cell.clone();
            }
        }
        written += step;
    }

    let viewport_base = start_idx + slice_len.saturating_sub(new_rows);
    let (cur_out_row, cur_out_col, cur_needs_wrap) =
        cursor_out.unwrap_or((total.saturating_sub(1), 0, false));

    let vp_cur_row = cur_out_row
        .saturating_sub(viewport_base)
        .min(new_rows.saturating_sub(1));
    let vp_cur_col = cur_out_col.min(new_cols.saturating_sub(1));
    grid.cursor.point = Point::new(Line(vp_cur_row as i32), Column(vp_cur_col));
    grid.cursor.input_needs_wrap = cur_needs_wrap;
    grid.cursor.template = saved_template;

    if old_display_offset > 0 {
        let clamped = old_display_offset.min(grid.history_size());
        if clamped > 0 {
            grid.scroll_display(Scroll::Delta(clamped as i32));
        }
    }

    let (in_s, in_e) = input_span.unwrap_or((cur_out_row, cur_out_row));
    let vp_in_s = in_s
        .saturating_sub(viewport_base)
        .min(new_rows.saturating_sub(1));
    let vp_in_e = in_e
        .saturating_sub(viewport_base)
        .min(new_rows.saturating_sub(1));

    SmartReflowOutcome {
        old_v_pos,
        input_start_row: vp_in_s,
        input_end_row: vp_in_e,
        is_bash_prompt,
    }
}

/// Align `alacritty_terminal`'s cursor right BEFORE sending `ResizePseudoConsole` to Git Bash
/// so GNU Readline's `_rl_redisplay_after_sigwinch` moves up `effective_old_v_pos` rows and
/// lands on the EXACT prompt start row (`input_start_row`) — eliminating both duplicate
/// `┗━$ <cmd>` lines on shrink and erased `┏━◤SPECTRE` headers on widen!
pub fn align_readline_cursor_for_sigwinch(
    term: &mut Term<SpectreEventProxy>,
    effective_old_v_pos: usize,
    mut input_start_row: usize,
    mut input_end_row: usize,
) {
    let grid = term.grid_mut();
    let rows = grid.screen_lines();
    let cols = grid.columns();
    if rows == 0 || cols == 0 {
        return;
    }

    // Fast path: 1-line prompt staying 1-line -> cursor already at `input_start_row`, zero flash!
    if effective_old_v_pos == 0 && input_start_row == input_end_row {
        return;
    }

    // Clear stale continuation rows (and start row when moving up from wrapped lines)
    let clear_from = if effective_old_v_pos == 0 {
        // Keep `input_start_row` text until Readline overwrites it with `\r\x1b[K` (zero flash),
        // only strip its WRAPLINE and erase the orphaned continuation rows below it.
        if let Some(last) = (cols > 0).then(|| &mut grid[Line(input_start_row as i32)][Column(cols - 1)]) {
            last.flags.remove(Flags::WRAPLINE);
        }
        input_start_row + 1
    } else {
        input_start_row
    };

    for r in clear_from..=input_end_row.min(rows - 1) {
        let row = &mut grid[Line(r as i32)];
        for c in 0..cols {
            row[Column(c)] = Cell::default();
        }
    }

    // Ensure `input_start_row + effective_old_v_pos` fits inside the visible viewport
    let target = input_start_row + effective_old_v_pos;
    if target >= rows {
        let scroll = (target + 1) - rows;
        let region = Line(0)..Line(rows as i32);
        grid.scroll_up::<Color>(&region, scroll);
        input_start_row = input_start_row.saturating_sub(scroll);
        input_end_row = input_end_row.saturating_sub(scroll);
        let _ = input_end_row;
    }

    let final_row = (input_start_row + effective_old_v_pos).min(rows - 1);
    grid.cursor.point = Point::new(Line(final_row as i32), Column(0));
    grid.cursor.input_needs_wrap = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_parser_preserves_spaces_in_filenames_and_recolumnizes_cleanly() {
        // Exact real Windows home directory `ls -C --color=always -T 0` output at 125 cols
        let raw = concat!(
            "\x1b[01;34m3D Objects\x1b[0m        \x1b[01;34mContacts\x1b[0m  \x1b[01;34mDocuments\x1b[0m  \x1b[01;34mIntelGraphicsProfiles\x1b[0m  \x1b[01;34mMusic\x1b[0m         \x1b[01;34mOneDrive\x1b[0m   \x1b[01;36mRecent\x1b[0m       \x1b[01;36mSendTo\x1b[0m      \x1b[01;34mVideos\x1b[0m\r\n",
            "\x1b[01;34mAppData\x1b[0m           \x1b[01;36mCookies\x1b[0m   \x1b[01;34mDownloads\x1b[0m  \x1b[01;34mLinks\x1b[0m                  \x1b[01;36mMy Documents\x1b[0m  \x1b[01;34mPictures\x1b[0m   \x1b[01;34mSaved Games\x1b[0m  \x1b[01;36mStart Menu\x1b[0m  \x1b[01;34mhello_rust\x1b[0m\r\n",
            "\x1b[01;36mApplication Data\x1b[0m  \x1b[01;34mDesktop\x1b[0m   \x1b[01;34mFavorites\x1b[0m  \x1b[01;36mLocal Settings\x1b[0m         \x1b[01;36mNetHood\x1b[0m       \x1b[01;36mPrintHood\x1b[0m  \x1b[01;34mSearches\x1b[0m     \x1b[01;36mTemplates\x1b[0m\r\n"
        );
        let block = parse_ls_output(raw.as_bytes()).expect("should parse ls output");
        assert_eq!(block.items.len(), 26);

        let names: Vec<String> = block
            .items
            .iter()
            .map(|it| plain_trimmed_text(&it.cells))
            .collect();
        assert!(names.contains(&"3D Objects".to_string()));
        assert!(names.contains(&"Application Data".to_string()));
        assert!(names.contains(&"My Documents".to_string()));
        assert!(names.contains(&"Saved Games".to_string()));
        assert!(names.contains(&"Start Menu".to_string()));
        assert!(names.contains(&"hello_rust".to_string()));
        assert!(names.contains(&"Videos".to_string()));

        // Verify color survived for directories (Blue + BOLD) and symlinks (Cyan + BOLD)
        let docs = block
            .items
            .iter()
            .find(|it| plain_trimmed_text(&it.cells) == "Documents")
            .unwrap();
        assert_eq!(docs.cells[0].fg, Color::Named(NamedColor::Blue));
        assert!(docs.cells[0].flags.contains(Flags::BOLD));

        // Re-layout for narrow 75-col window -> EVERY line strictly <= 75 chars, zero broken words!
        let (rows_75, plain_75) = format_ls_block_for_width(&block, 75);
        assert!(rows_75.len() >= 4);
        for line in &plain_75 {
            assert!(
                line.chars().count() <= 75,
                "Line exceeded 75 cols: '{line}'"
            );
        }
        let joined_75 = plain_75.join("\n");
        assert!(joined_75.contains("Videos"));
        assert!(joined_75.contains("hello_rust"));
        assert!(joined_75.contains("My Documents"));
        assert!(joined_75.contains("Saved Games"));

        // Re-layout back to wide 130-col window -> snaps back to compact 3 rows!
        let (rows_130, _) = format_ls_block_for_width(&block, 130);
        assert_eq!(rows_130.len(), 3);
    }

    #[test]
    fn header_formatter_never_exceeds_width_and_expands_back() {
        let rec = HeaderRecord {
            is_root: false,
            prompt_host: "SUS".to_string(),
            display_path: "~/Desktop/test/Test/SpecTerm/SpectreTerm".to_string(),
        };
        for w in [30usize, 38, 44, 52, 65, 100] {
            let cells = format_header_cells(&rec, w);
            assert!(
                cells.len() <= w,
                "Header width {} exceeded target {}",
                cells.len(),
                w
            );
            let txt = plain_trimmed_text(&cells);
            assert!(txt.starts_with("┏━◤SPECTRE"));
        }
        let wide_txt = plain_trimmed_text(&format_header_cells(&rec, 100));
        assert!(wide_txt.contains("~/Desktop/test/Test/SpecTerm/SpectreTerm"));
    }
}
