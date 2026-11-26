//! Exact SpecTerm UI Geometry, Multi-Tab + Binary Split-Pane Tree, and Hit-Testing.
//!
//! Every constant matches `src/styles.css` pixel-for-pixel in DIPs (96-DPI logical pixels).

pub const DEFAULT_WIN_W: f32 = 850.0;
pub const DEFAULT_WIN_H: f32 = 510.0;
pub const MIN_WIN_W: f32 = 400.0;
pub const MIN_WIN_H: f32 = 300.0;

pub const TITLEBAR_H: f32 = 36.0;
pub const WINDOW_RADIUS: f32 = 10.0;
pub const WIN_BTN_W: f32 = 36.0;

pub const TAB_H: f32 = 24.0;
pub const TAB_MIN_W: f32 = 96.0;
pub const TAB_MAX_W: f32 = 196.0;
pub const TAB_IDEAL_W: f32 = 154.0;
pub const TAB_GAP: f32 = 3.0;
pub const NEW_TAB_BTN_SIZE: f32 = 24.0;

pub const STAGE_PAD_LEFT: f32 = 12.0;
pub const STAGE_PAD_TOP: f32 = 6.0;
pub const STAGE_PAD_RIGHT: f32 = 8.0;
pub const STAGE_PAD_BOTTOM: f32 = 8.0;

pub const SPLIT_PANE_PAD_LEFT: f32 = 8.0;
pub const SPLIT_PANE_PAD_TOP: f32 = 4.0;
pub const SPLIT_PANE_PAD_RIGHT: f32 = 4.0;
pub const SPLIT_PANE_PAD_BOTTOM: f32 = 0.0;
pub const SPLIT_DIVIDER_PX: f32 = 1.0;
pub const SPLIT_DIVIDER_HIT_HALF: f32 = 4.0;

pub const SCROLLBAR_W: f32 = 7.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    #[inline]
    pub fn inset(&self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            x: self.x + left,
            y: self.y + top,
            w: (self.w - left - right).max(0.0),
            h: (self.h - top - bottom).max(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    /// Side-by-side (vertical divider line between left and right panes)
    Vertical,
    /// Stacked top/bottom (horizontal divider line between top and bottom panes)
    Horizontal,
}

#[derive(Debug, Clone)]
pub enum SplitNode {
    Leaf(u32),
    Split {
        id: u32,
        dir: SplitDir,
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    pub fn pane_count(&self) -> usize {
        match self {
            SplitNode::Leaf(_) => 1,
            SplitNode::Split { first, second, .. } => first.pane_count() + second.pane_count(),
        }
    }

    pub fn collect_panes(&self, out: &mut Vec<u32>) {
        match self {
            SplitNode::Leaf(id) => out.push(*id),
            SplitNode::Split { first, second, .. } => {
                first.collect_panes(out);
                second.collect_panes(out);
            }
        }
    }

    pub fn split_pane(&mut self, target_pane: u32, new_pane: u32, dir: SplitDir, split_id: u32) -> bool {
        match self {
            SplitNode::Leaf(id) if *id == target_pane => {
                *self = SplitNode::Split {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    first: Box::new(SplitNode::Leaf(target_pane)),
                    second: Box::new(SplitNode::Leaf(new_pane)),
                };
                true
            }
            SplitNode::Leaf(_) => false,
            SplitNode::Split { first, second, .. } => {
                first.split_pane(target_pane, new_pane, dir, split_id)
                    || second.split_pane(target_pane, new_pane, dir, split_id)
            }
        }
    }

    /// Removes `target_pane`, returning `(removed, replacement_focus_pane)`.
    pub fn remove_pane(&mut self, target_pane: u32) -> (bool, Option<u32>) {
        match self {
            SplitNode::Leaf(_) => (false, None),
            SplitNode::Split { first, second, .. } => {
                if let SplitNode::Leaf(id) = **first {
                    if id == target_pane {
                        let promoted = std::mem::replace(
                            second.as_mut(),
                            SplitNode::Leaf(0),
                        );
                        let focus = promoted.first_pane();
                        *self = promoted;
                        return (true, Some(focus));
                    }
                }
                if let SplitNode::Leaf(id) = **second {
                    if id == target_pane {
                        let promoted = std::mem::replace(
                            first.as_mut(),
                            SplitNode::Leaf(0),
                        );
                        let focus = promoted.first_pane();
                        *self = promoted;
                        return (true, Some(focus));
                    }
                }
                let (r1, f1) = first.remove_pane(target_pane);
                if r1 {
                    return (true, f1);
                }
                second.remove_pane(target_pane)
            }
        }
    }

    pub fn first_pane(&self) -> u32 {
        match self {
            SplitNode::Leaf(id) => *id,
            SplitNode::Split { first, .. } => first.first_pane(),
        }
    }

    pub fn set_split_ratio(&mut self, split_id: u32, new_ratio: f32) -> bool {
        match self {
            SplitNode::Leaf(_) => false,
            SplitNode::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split_id {
                    *ratio = new_ratio.clamp(0.15, 0.85);
                    true
                } else {
                    first.set_split_ratio(split_id, new_ratio)
                        || second.set_split_ratio(split_id, new_ratio)
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: u32,
    pub root: SplitNode,
    pub active_pane: u32,
}

impl Tab {
    pub fn has_splits(&self) -> bool {
        self.root.pane_count() > 1
    }

    pub fn all_panes(&self) -> Vec<u32> {
        let mut out = Vec::new();
        self.root.collect_panes(&mut out);
        out
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TabRect {
    pub tab_id: u32,
    pub rect: Rect,
    pub close_rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct PaneLayout {
    pub pane_id: u32,
    pub outer_rect: Rect,
    pub content_rect: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct DividerLayout {
    pub split_id: u32,
    pub dir: SplitDir,
    pub line_rect: Rect,
    pub hit_rect: Rect,
    pub container_rect: Rect,
}

#[derive(Debug, Clone)]
pub struct FrameLayout {
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub titlebar_rect: Rect,
    pub tabs: Vec<TabRect>,
    pub new_tab_rect: Rect,
    pub drag_region_rect: Rect,
    pub btn_min_rect: Rect,
    pub btn_max_rect: Rect,
    pub btn_close_rect: Rect,
    pub stage_rect: Rect,
    pub has_splits: bool,
    pub panes: Vec<PaneLayout>,
    pub dividers: Vec<DividerLayout>,
    // Overlay rects (always precomputed when visible)
    pub search_bar_rect: Rect,
    pub search_input_rect: Rect,
    pub search_case_rect: Rect,
    pub search_regex_rect: Rect,
    pub search_prev_rect: Rect,
    pub search_next_rect: Rect,
    pub search_close_rect: Rect,
    pub profile_menu_rect: Rect,
    pub busy_confirm_rect: Rect,
    pub busy_close_rect: Rect,
    pub busy_cancel_rect: Rect,
}

impl FrameLayout {
    pub fn compute(width: f32, height: f32, tabs: &[Tab], active_tab_idx: usize) -> Self {
        let titlebar_rect = Rect::new(0.0, 0.0, width, TITLEBAR_H);

        let controls_w = WIN_BTN_W * 3.0;
        let btn_close_rect = Rect::new(width - WIN_BTN_W, 0.0, WIN_BTN_W, TITLEBAR_H);
        let btn_max_rect = Rect::new(width - WIN_BTN_W * 2.0, 0.0, WIN_BTN_W, TITLEBAR_H);
        let btn_min_rect = Rect::new(width - WIN_BTN_W * 3.0, 0.0, WIN_BTN_W, TITLEBAR_H);

        let left_pad = 8.0;
        let max_left_w = (width - controls_w - 40.0).max(120.0);
        let avail_for_tabs = (max_left_w - NEW_TAB_BTN_SIZE - 8.0).max(48.0);
        let n = tabs.len().max(1) as f32;
        let total_gaps = TAB_GAP * (n - 1.0);
        // Shrink smoothly below TAB_MIN_W (down to 44px) when many tabs are open so tabs NEVER overlap + or window buttons
        let raw_w = (avail_for_tabs - total_gaps) / n;
        let tab_w = if raw_w < TAB_MIN_W {
            raw_w.max(44.0)
        } else {
            raw_w.min(TAB_IDEAL_W).clamp(TAB_MIN_W, TAB_MAX_W)
        };

        let tab_y = (TITLEBAR_H - TAB_H) * 0.5;
        let mut x = left_pad + 2.0;
        let max_tab_right = (btn_min_rect.x - NEW_TAB_BTN_SIZE - 12.0).max(x + 44.0);
        let mut tab_rects = Vec::with_capacity(tabs.len());
        for t in tabs {
            if x + 28.0 > max_tab_right {
                break;
            }
            let clamped_w = tab_w.min(max_tab_right - x).max(28.0);
            let r = Rect::new(x, tab_y, clamped_w, TAB_H);
            let close_r = Rect::new(r.right() - 6.0 - 16.0, tab_y + (TAB_H - 16.0) * 0.5, 16.0, 16.0);
            tab_rects.push(TabRect {
                tab_id: t.id,
                rect: r,
                close_rect: close_r,
            });
            x += clamped_w + TAB_GAP;
        }

        let new_tab_x = (x + 4.0).min(btn_min_rect.x - NEW_TAB_BTN_SIZE - 6.0);
        let new_tab_rect = Rect::new(
            new_tab_x,
            (TITLEBAR_H - NEW_TAB_BTN_SIZE) * 0.5,
            NEW_TAB_BTN_SIZE,
            NEW_TAB_BTN_SIZE,
        );
        let drag_x = new_tab_rect.right() + 4.0;
        let drag_region_rect = Rect::new(
            drag_x,
            0.0,
            (btn_min_rect.x - drag_x).max(0.0),
            TITLEBAR_H,
        );

        let stage_rect = Rect::new(
            STAGE_PAD_LEFT,
            TITLEBAR_H + STAGE_PAD_TOP,
            (width - STAGE_PAD_LEFT - STAGE_PAD_RIGHT).max(20.0),
            (height - TITLEBAR_H - STAGE_PAD_TOP - STAGE_PAD_BOTTOM).max(20.0),
        );

        let mut panes = Vec::new();
        let mut dividers = Vec::new();
        let mut has_splits = false;
        if let Some(active) = tabs.get(active_tab_idx) {
            has_splits = active.has_splits();
            layout_split_node(
                &active.root,
                stage_rect,
                has_splits,
                &mut panes,
                &mut dividers,
            );
        }

        // Search bar pill (top-right inside stage, matching `#search-bar`)
        let sb_w = 368.0_f32.min((width - 28.0).max(220.0));
        let sb_h = 32.0;
        let search_bar_rect = Rect::new(width - 14.0 - sb_w, TITLEBAR_H + 8.0, sb_w, sb_h);
        let btn_y = search_bar_rect.y + 5.0;
        let search_close_rect = Rect::new(search_bar_rect.right() - 6.0 - 22.0, btn_y, 22.0, 22.0);
        let search_next_rect = Rect::new(search_close_rect.x - 4.0 - 22.0, btn_y, 22.0, 22.0);
        let search_prev_rect = Rect::new(search_next_rect.x - 4.0 - 22.0, btn_y, 22.0, 22.0);
        let search_regex_rect = Rect::new(search_prev_rect.x - 4.0 - 24.0, btn_y, 24.0, 22.0);
        let search_case_rect = Rect::new(search_regex_rect.x - 4.0 - 26.0, btn_y, 26.0, 22.0);
        let search_input_rect = Rect::new(
            search_bar_rect.x + 10.0,
            search_bar_rect.y + 4.0,
            (search_case_rect.x - search_bar_rect.x - 52.0).max(60.0),
            24.0,
        );

        // Profile menu (anchored beneath `+` button)
        let pm_w = 248.0;
        let pm_x = new_tab_rect.x.min(width - pm_w - 10.0).max(10.0);
        let profile_menu_rect = Rect::new(pm_x, TITLEBAR_H + 6.0, pm_w, 260.0);

        // Busy confirm dialog (top-center pill)
        let bc_w = 360.0_f32.min(width - 24.0);
        let bc_h = 38.0;
        let busy_confirm_rect = Rect::new((width - bc_w) * 0.5, TITLEBAR_H + 10.0, bc_w, bc_h);
        let busy_cancel_rect = Rect::new(busy_confirm_rect.right() - 10.0 - 54.0, busy_confirm_rect.y + 7.0, 54.0, 24.0);
        let busy_close_rect = Rect::new(busy_cancel_rect.x - 6.0 - 58.0, busy_confirm_rect.y + 7.0, 58.0, 24.0);

        Self {
            width,
            height,
            titlebar_rect,
            tabs: tab_rects,
            new_tab_rect,
            drag_region_rect,
            btn_min_rect,
            btn_max_rect,
            btn_close_rect,
            stage_rect,
            has_splits,
            panes,
            dividers,
            search_bar_rect,
            search_input_rect,
            search_case_rect,
            search_regex_rect,
            search_prev_rect,
            search_next_rect,
            search_close_rect,
            profile_menu_rect,
            busy_confirm_rect,
            busy_close_rect,
            busy_cancel_rect,
        }
    }

    /// Spatial `Alt+Arrow` navigation between split panes in the current tab.
    pub fn find_neighbor_pane(&self, current_id: u32, dx: i32, dy: i32) -> Option<u32> {
        let cur = self.panes.iter().find(|p| p.pane_id == current_id)?.outer_rect;
        let cx = cur.x + cur.w * 0.5;
        let cy = cur.y + cur.h * 0.5;

        let mut best: Option<(u32, f32)> = None;
        for cand in &self.panes {
            if cand.pane_id == current_id {
                continue;
            }
            let r = cand.outer_rect;
            let tx = r.x + r.w * 0.5;
            let ty = r.y + r.h * 0.5;
            let vx = tx - cx;
            let vy = ty - cy;

            let in_dir = (dx > 0 && vx > 4.0)
                || (dx < 0 && vx < -4.0)
                || (dy > 0 && vy > 4.0)
                || (dy < 0 && vy < -4.0);
            if !in_dir {
                continue;
            }

            let score = if dx != 0 {
                vx.abs() + vy.abs() * 2.5
            } else {
                vy.abs() + vx.abs() * 2.5
            };
            if best.map(|(_, b)| score < b).unwrap_or(true) {
                best = Some((cand.pane_id, score));
            }
        }
        best.map(|(id, _)| id)
    }
}

fn layout_split_node(
    node: &SplitNode,
    rect: Rect,
    has_splits: bool,
    panes: &mut Vec<PaneLayout>,
    dividers: &mut Vec<DividerLayout>,
) {
    match node {
        SplitNode::Leaf(pane_id) => {
            let content_rect = if has_splits {
                rect.inset(
                    SPLIT_PANE_PAD_LEFT,
                    SPLIT_PANE_PAD_TOP,
                    SPLIT_PANE_PAD_RIGHT,
                    SPLIT_PANE_PAD_BOTTOM,
                )
            } else {
                rect
            };
            panes.push(PaneLayout {
                pane_id: *pane_id,
                outer_rect: rect,
                content_rect,
            });
        }
        SplitNode::Split {
            id,
            dir,
            ratio,
            first,
            second,
        } => match dir {
            SplitDir::Vertical => {
                let first_w = ((rect.w - SPLIT_DIVIDER_PX) * *ratio).round().max(40.0);
                let div_x = rect.x + first_w;
                let second_x = div_x + SPLIT_DIVIDER_PX;
                let second_w = (rect.right() - second_x).max(40.0);

                dividers.push(DividerLayout {
                    split_id: *id,
                    dir: SplitDir::Vertical,
                    line_rect: Rect::new(div_x, rect.y, SPLIT_DIVIDER_PX, rect.h),
                    hit_rect: Rect::new(
                        div_x - SPLIT_DIVIDER_HIT_HALF,
                        rect.y,
                        SPLIT_DIVIDER_PX + SPLIT_DIVIDER_HIT_HALF * 2.0,
                        rect.h,
                    ),
                    container_rect: rect,
                });

                layout_split_node(
                    first,
                    Rect::new(rect.x, rect.y, first_w, rect.h),
                    has_splits,
                    panes,
                    dividers,
                );
                layout_split_node(
                    second,
                    Rect::new(second_x, rect.y, second_w, rect.h),
                    has_splits,
                    panes,
                    dividers,
                );
            }
            SplitDir::Horizontal => {
                let first_h = ((rect.h - SPLIT_DIVIDER_PX) * *ratio).round().max(40.0);
                let div_y = rect.y + first_h;
                let second_y = div_y + SPLIT_DIVIDER_PX;
                let second_h = (rect.bottom() - second_y).max(40.0);

                dividers.push(DividerLayout {
                    split_id: *id,
                    dir: SplitDir::Horizontal,
                    line_rect: Rect::new(rect.x, div_y, rect.w, SPLIT_DIVIDER_PX),
                    hit_rect: Rect::new(
                        rect.x,
                        div_y - SPLIT_DIVIDER_HIT_HALF,
                        rect.w,
                        SPLIT_DIVIDER_PX + SPLIT_DIVIDER_HIT_HALF * 2.0,
                    ),
                    container_rect: rect,
                });

                layout_split_node(
                    first,
                    Rect::new(rect.x, rect.y, rect.w, first_h),
                    has_splits,
                    panes,
                    dividers,
                );
                layout_split_node(
                    second,
                    Rect::new(rect.x, second_y, rect.w, second_h),
                    has_splits,
                    panes,
                    dividers,
                );
            }
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileMenuItemKind {
    Copy,
    Paste,
    ClearTerminal,
    Find,
    EffectsSubmenu,
    MinimizeEffect(String),
    Shell(String),
    SplitVertical,
    SplitHorizontal,
    ExplorerContextInstall,
    ExplorerContextUninstall,
}

#[derive(Debug, Clone)]
pub struct ProfileMenuItem {
    pub label: String,
    pub tag: String,
    pub kind: ProfileMenuItemKind,
    pub divider_before: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverState {
    None,
    Tab(u32),
    TabClose(u32),
    NewTab,
    WinMin,
    WinMax,
    WinClose,
    Divider(u32),
    SearchCase,
    SearchRegex,
    SearchPrev,
    SearchNext,
    SearchClose,
    ProfileItem(usize),
    SubmenuItem(usize),
    BusyClose,
    BusyCancel,
}
