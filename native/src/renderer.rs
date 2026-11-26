//! Hardware GPU Renderer: Direct3D 11 + DXGI Premultiplied-Alpha Composition SwapChain +
//! DirectComposition + Direct2D + DirectWrite5 (100% offline embedded fonts).
//!
//! Renders the exact SpecTerm aesthetic pixel-for-pixel with zero Chromium/WebView2/JS:
//! - Rounded smoky charcoal glass container with vertical gradient & crisp glass edges
//! - 36px frameless titlebar with floating frosted-glass pill tabs, `>_` vector glyph,
//!   background activity dot, `+` button, and crisp `— □/❐ ×` window controls
//! - Multi-pane splits with 1px glass dividers, 0.78 inactive dim, and focused top hairline
//! - High-speed batched terminal grid with custom pixel-snapped vector box-drawing geometry
//! - Slim luminous slate-ice 2px pill Bar Cursor with vertical gradient, soft glow & breathe
//! - Auto-hiding 7px overlay scrollbar, selection/search highlights, Ctrl+Hover link underline
//! - Native floating glass overlays (Scrollback Search, Shell Profile Menu, Busy Close Guard)

use crate::layout::{
    FrameLayout, HoverState, PaneLayout, ProfileMenuItem, Rect, SplitDir, SCROLLBAR_W,
    TITLEBAR_H, WINDOW_RADIUS,
};
use crate::session::PaneSession;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use std::collections::HashMap;
use std::time::Instant;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_numerics::{Matrix3x2, Vector2};

// 100% offline embedded font binaries (zero system install, zero network)
static FIRA_CODE_TTF: &[u8] = include_bytes!("../fonts/FiraCode-Regular.ttf");
static INTER_TTF: &[u8] = include_bytes!("../fonts/Inter-Variable.ttf");
static NOTO_SYM2_TTF: &[u8] = include_bytes!("../fonts/NotoSansSymbols2-Regular.ttf");

// Exact SpecTerm 16-color palette (from src/main.js TERMINAL_THEME)
const ANSI_16: [(u8, u8, u8); 16] = [
    (0x1e, 0x20, 0x26), // 0  Black
    (0xe0, 0x52, 0x52), // 1  Red
    (0x4e, 0xc9, 0x70), // 2  Green
    (0xe5, 0xc0, 0x7b), // 3  Yellow
    (0x5b, 0x85, 0xaa), // 4  Blue
    (0xb8, 0x7f, 0xd8), // 5  Magenta
    (0x56, 0xb6, 0xc2), // 6  Cyan
    (0xcf, 0xd6, 0xe0), // 7  White
    (0x62, 0x6a, 0x78), // 8  BrightBlack
    (0xff, 0x6b, 0x6b), // 9  BrightRed
    (0x6b, 0xe5, 0x85), // 10 BrightGreen
    (0xff, 0xd6, 0x8a), // 11 BrightYellow
    (0x7a, 0xa2, 0xf7), // 12 BrightBlue
    (0xd4, 0x9e, 0xff), // 13 BrightMagenta
    (0x73, 0xda, 0xca), // 14 BrightCyan
    (0xff, 0xff, 0xff), // 15 BrightWhite
];
const FG_DEFAULT: (u8, u8, u8) = (0xd0, 0xd5, 0xdd);

#[inline]
fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
fn to_rect_f(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

#[inline]
fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct SearchUiState<'a> {
    pub open: bool,
    pub query: &'a str,
    pub case_sensitive: bool,
    pub regex: bool,
    pub active_idx: Option<usize>,
    pub total_matches: usize,
}

pub struct ProfileMenuUiState<'a> {
    pub open: bool,
    pub items: &'a [ProfileMenuItem],
    pub origin: Rect,
    pub submenu_open: bool,
    pub submenu_items: &'a [ProfileMenuItem],
    pub submenu_origin: Rect,
    pub active_effect_id: &'a str,
}

pub struct BusyConfirmUiState<'a> {
    pub open: bool,
    pub message: &'a str,
}

pub struct RenderState<'a> {
    pub layout: &'a FrameLayout,
    pub tabs: &'a [crate::layout::Tab],
    pub active_tab_idx: usize,
    pub panes: &'a HashMap<u32, PaneSession>,
    pub glass_opacity: f32,
    pub maximized: bool,
    pub window_focused: bool,
    pub drag_over: bool,
    pub hover: HoverState,
    pub dragging_divider: Option<u32>,
    pub cursor_phase: f32, // 0.0..1.0 breathe cycle
    pub now: Instant,
    pub search: SearchUiState<'a>,
    pub profile_menu: ProfileMenuUiState<'a>,
    pub busy_confirm: BusyConfirmUiState<'a>,
}

pub struct CellMetrics {
    pub cell_w: f32,
    pub cell_h: f32,
    pub baseline: f32,
    pub font_size: f32,
}

struct GlyphFaceCache {
    face: IDWriteFontFace,
    ascii_glyphs: [u16; 95], // 0x20..=0x7E
}

struct TermFormats {
    regular: IDWriteTextFormat,
    bold: IDWriteTextFormat,
    italic: IDWriteTextFormat,
    bold_italic: IDWriteTextFormat,
    noto_sym: IDWriteTextFormat,
    face_regular: Option<GlyphFaceCache>,
    face_bold: Option<GlyphFaceCache>,
    face_italic: Option<GlyphFaceCache>,
    face_bold_italic: Option<GlyphFaceCache>,
    metrics: CellMetrics,
}

pub struct GpuRenderer {
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    dc: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    _dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    dwrite: IDWriteFactory5,
    _mem_loader: IDWriteInMemoryFontFileLoader,
    font_collection: IDWriteFontCollection1,
    font_fallback: IDWriteFontFallback,
    // Cached reusable brushes, strokes, and geometry (zero per-frame COM allocations!)
    solid_brush: ID2D1SolidColorBrush,
    cursor_brush: Option<ID2D1LinearGradientBrush>,
    round_stroke: ID2D1StrokeStyle,
    bg_brush: Option<ID2D1LinearGradientBrush>,
    bg_brush_key: (u32, u32), // (height_tenths, opacity_thousandths)
    window_clip_geo: Option<ID2D1RoundedRectangleGeometry>,
    window_clip_key: (u32, u32), // (w_tenths, h_tenths)
    // Text formats
    term_formats: TermFormats,
    ui_tab_fmt: IDWriteTextFormat,
    ui_small_fmt: IDWriteTextFormat,
    ui_menu_fmt: IDWriteTextFormat,
    ui_mono_fmt: IDWriteTextFormat,
    ui_tag_fmt: IDWriteTextFormat,
    // Reusable scratch buffers
    utf16_buf: Vec<u16>,
    glyph_indices_buf: Vec<u16>,
    glyph_advances_buf: Vec<f32>,
    snap_cells: Vec<SnapCell>,
    snap_extra: Vec<(usize, Vec<char>)>,
    // Current physical surface size & DPI
    phys_w: u32,
    phys_h: u32,
    dpi: f32,
}

#[derive(Clone, Copy)]
struct SnapCell {
    c: char,
    fg: D2D1_COLOR_F,
    bg: Option<D2D1_COLOR_F>,
    flags: Flags,
    has_extra: bool,
}

impl GpuRenderer {
    pub fn new(hwnd: HWND, phys_w: u32, phys_h: u32, dpi: f32, font_size: f32) -> Result<Self, String> {
        unsafe {
            let safe_w = phys_w.max(16);
            let safe_h = phys_h.max(16);

            // 1. Create D3D11 device (hardware first, WARP fallback if needed)
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut d3d_device: Option<ID3D11Device> = None;
            let hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                None,
            );
            if hr.is_err() || d3d_device.is_none() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    windows::Win32::Foundation::HMODULE::default(),
                    flags,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    None,
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
            }
            let d3d_device = d3d_device.ok_or("D3D11 device missing")?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;

            // 2. Create DXGI Premultiplied-Alpha Composition SwapChain
            let adapter: IDXGIAdapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter failed: {e}"))?;
            let dxgi_factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| format!("GetParent IDXGIFactory2 failed: {e}"))?;

            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: safe_w,
                Height: safe_h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain: IDXGISwapChain1 = dxgi_factory
                .CreateSwapChainForComposition(&dxgi_device, &sc_desc, None)
                .map_err(|e| format!("CreateSwapChainForComposition failed: {e}"))?;

            // 3. Attach SwapChain to HWND via DirectComposition (zero GDI flicker!)
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice failed: {e}"))?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
            let dcomp_visual = dcomp_device
                .CreateVisual()
                .map_err(|e| format!("CreateVisual failed: {e}"))?;
            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent failed: {e}"))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| format!("SetRoot failed: {e}"))?;
            dcomp_device
                .Commit()
                .map_err(|e| format!("DComp Commit failed: {e}"))?;

            // 4. Create Direct2D Factory + Device + DeviceContext
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                None,
            )
            .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let d2d_device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| format!("D2D CreateDevice failed: {e}"))?;
            let dc = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext failed: {e}"))?;

            dc.SetDpi(dpi, dpi);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            // 5. Bind SwapChain backbuffer as D2D Target Bitmap
            bind_swapchain_target(&dc, &swap_chain, dpi)?;

            // 6. Initialize DirectWrite5 + 100% Offline Embedded Fonts
            let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
            let (mem_loader, font_collection, font_fallback) = load_embedded_fonts(&dwrite)?;

            // 7. Reusable brushes & stroke styles
            let solid_brush = dc
                .CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)
                .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

            // Cached vertical `#c2e0fa -> #7eaed9` cursor pill gradient brush (zero per-frame COM alloc!)
            let cur_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(0xc2, 0xe0, 0xfa, 1.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(0x7e, 0xae, 0xd9, 1.0),
                },
            ];
            let cursor_brush = ID2D1RenderTarget::CreateGradientStopCollection(
                &dc,
                &cur_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
            .ok()
            .and_then(|sc| {
                let lg = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: pt(0.0, 0.0),
                    endPoint: pt(0.0, 16.0),
                };
                dc.CreateLinearGradientBrush(&lg, None, &sc).ok()
            });

            let round_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = ID2D1Factory::CreateStrokeStyle(&d2d_factory, &round_props, None)
                .map_err(|e| format!("CreateStrokeStyle(round) failed: {e}"))?;

            // 8. Build text formats (terminal + UI)
            let term_formats =
                create_term_formats(&dwrite, &font_collection, &font_fallback, font_size)?;
            let ui_tab_fmt = create_ui_format(
                &dwrite,
                &font_collection,
                "Inter",
                11.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                true,
            )?;
            let ui_small_fmt = create_ui_format(
                &dwrite,
                &font_collection,
                "Inter",
                11.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?;
            let ui_menu_fmt = create_ui_format(
                &dwrite,
                &font_collection,
                "Inter",
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                true,
            )?;
            let ui_tag_fmt = create_ui_format(
                &dwrite,
                &font_collection,
                "Inter",
                10.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                false,
            )?;
            let ui_mono_fmt = create_ui_format(
                &dwrite,
                &font_collection,
                "Fira Code",
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                false,
            )?;

            Ok(Self {
                _d3d_device: d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                dc,
                swap_chain,
                _dcomp_device: dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                dwrite,
                _mem_loader: mem_loader,
                font_collection,
                font_fallback,
                solid_brush,
                cursor_brush,
                round_stroke,
                bg_brush: None,
                bg_brush_key: (0, 0),
                window_clip_geo: None,
                window_clip_key: (0, 0),
                term_formats,
                ui_tab_fmt,
                ui_small_fmt,
                ui_menu_fmt,
                ui_mono_fmt,
                ui_tag_fmt,
                utf16_buf: Vec::with_capacity(512),
                glyph_indices_buf: Vec::with_capacity(512),
                glyph_advances_buf: Vec::with_capacity(512),
                snap_cells: Vec::with_capacity(4096),
                snap_extra: Vec::new(),
                phys_w: safe_w,
                phys_h: safe_h,
                dpi,
            })
        }
    }

    pub fn cell_metrics(&self) -> &CellMetrics {
        &self.term_formats.metrics
    }

    pub fn d3d_device(&self) -> &ID3D11Device {
        &self._d3d_device
    }

    /// Clones COM handles to SpecTerm's live DirectComposition device, root visual, and
    /// swapchain so transitions can perform a 100% atomic single-Commit visual handoff
    /// (zero empty frames, zero double-alpha frames, zero flicker!).
    pub fn dcomp_handoff(&self) -> (IDCompositionDevice, IDCompositionVisual, IDXGISwapChain1) {
        (
            self._dcomp_device.clone(),
            self._dcomp_visual.clone(),
            self.swap_chain.clone(),
        )
    }

    /// Ultra-fast (<0.05ms) GPU-to-GPU copy of the live swapchain backbuffer (must be called
    /// right after `dc.EndDraw()` and right BEFORE `swap_chain.Present()` so FLIP_SEQUENTIAL
    /// `GetBuffer(0)` is guaranteed to hold the exact freshly rendered frame).
    unsafe fn copy_backbuffer_texture(&self) -> Option<ID3D11Texture2D> {
        let backbuf: ID3D11Texture2D = self.swap_chain.GetBuffer(0).ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        backbuf.GetDesc(&mut desc);
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.CPUAccessFlags = 0;
        let mut tex: Option<ID3D11Texture2D> = None;
        self._d3d_device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .ok()?;
        let tex = tex?;
        let ctx = self._d3d_device.GetImmediateContext().ok()?;
        ctx.CopyResource(&tex, &backbuf);
        ctx.Flush();
        Some(tex)
    }

    #[allow(dead_code)]
    pub fn dpi(&self) -> f32 {
        self.dpi
    }

    pub fn set_font_size(&mut self, font_size: f32) {
        if (self.term_formats.metrics.font_size - font_size).abs() < 0.05 {
            return;
        }
        if let Ok(fmts) = unsafe {
            create_term_formats(
                &self.dwrite,
                &self.font_collection,
                &self.font_fallback,
                font_size,
            )
        } {
            self.term_formats = fmts;
        }
    }

    pub fn resize(&mut self, phys_w: u32, phys_h: u32, dpi: f32) {
        let safe_w = phys_w.max(16);
        let safe_h = phys_h.max(16);
        if safe_w == self.phys_w && safe_h == self.phys_h && (dpi - self.dpi).abs() < 0.1 {
            return;
        }
        unsafe {
            self.dc.SetTarget(None);
            if self
                .swap_chain
                .ResizeBuffers(2, safe_w, safe_h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                .is_ok()
            {
                self.phys_w = safe_w;
                self.phys_h = safe_h;
                self.dpi = dpi;
                self.dc.SetDpi(dpi, dpi);
                let _ = bind_swapchain_target(&self.dc, &self.swap_chain, dpi);
            }
        }
    }

    pub fn compute_pane_grid_size(&self, content_rect: Rect) -> (u16, u16) {
        let cw = self.term_formats.metrics.cell_w.max(4.0);
        let ch = self.term_formats.metrics.cell_h.max(8.0);
        // Overlay scrollbar floats on top without stealing columns (matches xterm.js 98 cols at 850px)
        let usable_w = content_rect.w.max(cw * 10.0);
        let cols = (usable_w / cw).floor().max(10.0) as u16;
        let rows = (content_rect.h / ch).floor().max(5.0) as u16;
        (rows, cols)
    }

    pub fn render(&mut self, state: &RenderState<'_>) {
        let _ = self.render_inner(state, false);
    }

    /// Renders a fresh frame and captures its exact pre-Present backbuffer on the GPU (`<0.05ms`)
    /// for zero-staleness Spectre Liquid Genie transitions.
    pub fn render_and_capture(&mut self, state: &RenderState<'_>) -> Option<ID3D11Texture2D> {
        self.render_inner(state, true)
    }

    fn render_inner(
        &mut self,
        state: &RenderState<'_>,
        capture_snapshot: bool,
    ) -> Option<ID3D11Texture2D> {
        unsafe {
            let w = state.layout.width;
            let h = state.layout.height;
            let radius = if state.maximized { 0.0 } else { WINDOW_RADIUS };

            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // Cached rounded window clip mask (zero per-frame geometry allocation!)
            let pushed_window_clip = if radius > 0.0 {
                let clip_key = ((w * 10.0) as u32, (h * 10.0) as u32);
                if self.window_clip_key != clip_key || self.window_clip_geo.is_none() {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: w,
                            bottom: h,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    };
                    self.window_clip_geo = self._d2d_factory.CreateRoundedRectangleGeometry(&rr).ok();
                    self.window_clip_key = clip_key;
                }
                if let Some(ref geo) = self.window_clip_geo {
                    let params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: w,
                            bottom: h,
                        },
                        geometricMask: std::mem::ManuallyDrop::new(Some(geo.clone().into())),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: Matrix3x2::identity(),
                        opacity: 1.0,
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    self.dc.PushLayer(&params, None);
                    let mut p = params;
                    std::mem::ManuallyDrop::drop(&mut p.geometricMask);
                    true
                } else {
                    false
                }
            } else {
                false
            };

            // 1. Cached smoky charcoal glass vertical linear gradient background
            let top_a = state.glass_opacity.clamp(0.45, 0.96);
            let bg_key = ((h * 10.0) as u32, (top_a * 1000.0) as u32);
            if self.bg_brush_key != bg_key || self.bg_brush.is_none() {
                let bot_a = (top_a + 0.03).min(0.99);
                let bg_stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: rgba(26, 28, 32, top_a),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: rgba(17, 19, 22, bot_a),
                    },
                ];
                self.bg_brush = ID2D1RenderTarget::CreateGradientStopCollection(
                    &self.dc,
                    &bg_stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )
                .ok()
                .and_then(|stop_col| {
                    let lg_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: pt(0.0, 0.0),
                        endPoint: pt(0.0, h),
                    };
                    self.dc
                        .CreateLinearGradientBrush(&lg_props, None, &stop_col)
                        .ok()
                });
                self.bg_brush_key = bg_key;
            }
            if let Some(ref bg_brush) = self.bg_brush {
                self.dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: h,
                    },
                    bg_brush,
                );
            }

            // 2. Titlebar bottom hairline (`rgba(255,255,255,0.055)`)
            self.set_color(rgba(255, 255, 255, 0.055));
            self.dc.DrawLine(
                pt(0.0, TITLEBAR_H - 0.5),
                pt(w, TITLEBAR_H - 0.5),
                &self.solid_brush,
                1.0,
                None,
            );

            // 3. Titlebar tabs, `+` button, and `— □ ×` controls
            self.draw_titlebar(state);

            // 4. Terminal panes & split dividers
            self.draw_stage(state);

            // 5. Floating Glass Overlays (hidden unless open)
            if state.search.open {
                self.draw_search_overlay(state);
            }
            if state.profile_menu.open {
                self.draw_profile_menu(state);
            }
            if state.busy_confirm.open {
                self.draw_busy_confirm(state);
            }

            // 6. Outer glass border + subtle top inner highlight sheen
            if !state.maximized {
                // Top inner highlight sheen (`inset 0 1px 0 rgba(255,255,255,0.07)`)
                self.set_color(rgba(255, 255, 255, 0.07));
                self.dc.DrawLine(
                    pt(radius, 1.5),
                    pt(w - radius, 1.5),
                    &self.solid_brush,
                    1.0,
                    None,
                );
            }

            if pushed_window_clip {
                self.dc.PopLayer();
            }

            if !state.maximized {
                let border_color = if state.drag_over {
                    rgba(122, 162, 247, 0.55)
                } else {
                    rgba(255, 255, 255, 0.095)
                };
                self.set_color(border_color);
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.5,
                        top: 0.5,
                        right: w - 0.5,
                        bottom: h - 0.5,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.dc
                    .DrawRoundedRectangle(&rr, &self.solid_brush, 1.0, None);
            }

            let _ = self.dc.EndDraw(None, None);
            let snapshot = if capture_snapshot {
                self.copy_backbuffer_texture()
            } else {
                None
            };
            // Non-blocking flip on DirectComposition SwapChain: DWM already VSyncs composition
            // with zero tearing, while Present(0) eliminates 16ms UI-thread input stalls!
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
            snapshot
        }
    }

    unsafe fn set_color(&self, c: D2D1_COLOR_F) {
        self.solid_brush.SetColor(&c);
    }

    unsafe fn draw_titlebar(&mut self, state: &RenderState<'_>) {
        let layout = state.layout;
        let active_tab_id = state.tabs.get(state.active_tab_idx).map(|t| t.id);

        // Draw floating-pill tabs
        for (idx, tr) in layout.tabs.iter().enumerate() {
            let tab = &state.tabs[idx];
            let is_active = Some(tab.id) == active_tab_id;
            let is_hover = matches!(state.hover, HoverState::Tab(id) | HoverState::TabClose(id) if id == tab.id);
            let is_close_hover = matches!(state.hover, HoverState::TabClose(id) if id == tab.id);

            let (title, is_root, is_exited, has_activity) =
                if let Some(p) = state.panes.get(&tab.active_pane) {
                    (
                        p.title(),
                        p.is_root(),
                        p.is_exited(),
                        !is_active && tab.all_panes().iter().any(|pid| {
                            state.panes.get(pid).map(|ps| ps.has_activity()).unwrap_or(false)
                        }),
                    )
                } else {
                    ("SpecTerm".to_string(), false, false, false)
                };

            let rr = D2D1_ROUNDED_RECT {
                rect: to_rect_f(tr.rect),
                radiusX: 6.5,
                radiusY: 6.5,
            };

            if is_active {
                // Subtle drop shadow under active pill
                let shadow_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: tr.rect.x,
                        top: tr.rect.y + 1.0,
                        right: tr.rect.right(),
                        bottom: tr.rect.bottom() + 1.0,
                    },
                    radiusX: 6.5,
                    radiusY: 6.5,
                };
                self.set_color(rgba(0, 0, 0, 0.22));
                self.dc.FillRoundedRectangle(&shadow_rr, &self.solid_brush);

                // Frosted pill fill
                self.set_color(rgba(255, 255, 255, 0.085));
                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);

                // Top inner sheen
                self.set_color(rgba(255, 255, 255, 0.08));
                self.dc.DrawLine(
                    pt(tr.rect.x + 6.0, tr.rect.y + 1.0),
                    pt(tr.rect.right() - 6.0, tr.rect.y + 1.0),
                    &self.solid_brush,
                    1.0,
                    None,
                );

                // Crisp 1px pill ring
                let border_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: tr.rect.x + 0.5,
                        top: tr.rect.y + 0.5,
                        right: tr.rect.right() - 0.5,
                        bottom: tr.rect.bottom() - 0.5,
                    },
                    radiusX: 6.5,
                    radiusY: 6.5,
                };
                self.set_color(rgba(255, 255, 255, 0.09));
                self.dc
                    .DrawRoundedRectangle(&border_rr, &self.solid_brush, 1.0, None);
            } else if is_hover {
                self.set_color(rgba(255, 255, 255, 0.045));
                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
            }

            // `>_` vector terminal prompt icon (`11x11` at `x + 9`, vertically centered)
            let ix = tr.rect.x + 9.0;
            let iy = tr.rect.y + (tr.rect.h - 11.0) * 0.5;
            let s = 11.0 / 12.0;
            let icon_color = if is_root {
                rgba(0xe0, 0x52, 0x52, 0.95)
            } else if is_exited {
                rgba(0xe0, 0x52, 0x52, 0.65)
            } else if is_active {
                rgba(0xe6, 0xeb, 0xf2, 0.85)
            } else if is_hover {
                rgba(0xde, 0xe4, 0xee, 0.72)
            } else {
                rgba(0xca, 0xd2, 0xde, 0.48)
            };
            self.set_color(icon_color);
            // Chevron `>`
            self.dc.DrawLine(
                pt(ix + 2.25 * s, iy + 3.25 * s),
                pt(ix + 5.25 * s, iy + 6.0 * s),
                &self.solid_brush,
                1.35,
                &self.round_stroke,
            );
            self.dc.DrawLine(
                pt(ix + 5.25 * s, iy + 6.0 * s),
                pt(ix + 2.25 * s, iy + 8.75 * s),
                &self.solid_brush,
                1.35,
                &self.round_stroke,
            );
            // Underscore `_`
            self.dc.DrawLine(
                pt(ix + 6.5 * s, iy + 8.75 * s),
                pt(ix + 9.75 * s, iy + 8.75 * s),
                &self.solid_brush,
                1.35,
                &self.round_stroke,
            );

            // Tab title text (`Inter` 11.5px Medium)
            let text_color = if is_active {
                rgba(0xe6, 0xeb, 0xf2, 1.0)
            } else if is_hover {
                rgba(0xde, 0xe4, 0xee, 0.82)
            } else {
                rgba(0xca, 0xd2, 0xde, 0.50)
            };
            self.set_color(text_color);
            let title_x = ix + 11.0 + 6.0;
            let title_w = (tr.close_rect.x - title_x - 3.0).max(16.0);
            let title_rect = D2D_RECT_F {
                left: title_x,
                top: tr.rect.y,
                right: title_x + title_w,
                bottom: tr.rect.bottom(),
            };
            self.utf16_buf.clear();
            self.utf16_buf.extend(title.encode_utf16());
            self.dc.DrawText(
                &self.utf16_buf,
                &self.ui_tab_fmt,
                &title_rect,
                &self.solid_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Tab close `×` button (visible on active or hover)
            if is_active || is_hover {
                if is_close_hover {
                    let crr = D2D1_ROUNDED_RECT {
                        rect: to_rect_f(tr.close_rect),
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    self.set_color(rgba(255, 255, 255, 0.12));
                    self.dc.FillRoundedRectangle(&crr, &self.solid_brush);
                }
                let cx = tr.close_rect.x + 4.0;
                let cy = tr.close_rect.y + 4.0;
                let close_col = if is_close_hover {
                    rgba(255, 255, 255, 1.0)
                } else if is_hover {
                    rgba(0xe6, 0xeb, 0xf2, 0.72)
                } else {
                    rgba(0xe6, 0xeb, 0xf2, 0.55)
                };
                self.set_color(close_col);
                self.dc.DrawLine(
                    pt(cx + 1.5, cy + 1.5),
                    pt(cx + 6.5, cy + 6.5),
                    &self.solid_brush,
                    1.25,
                    &self.round_stroke,
                );
                self.dc.DrawLine(
                    pt(cx + 6.5, cy + 1.5),
                    pt(cx + 1.5, cy + 6.5),
                    &self.solid_brush,
                    1.25,
                    &self.round_stroke,
                );
            }

            // Subtle glowing `#8cc2f5` activity dot on background tabs
            if has_activity {
                let dot_cx = tr.rect.right() - 6.5;
                let dot_cy = tr.rect.y + 6.5;
                self.set_color(rgba(140, 194, 245, 0.28));
                self.dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(dot_cx, dot_cy),
                        radiusX: 4.5,
                        radiusY: 4.5,
                    },
                    &self.solid_brush,
                );
                self.set_color(rgba(0x8c, 0xc2, 0xf5, 1.0));
                self.dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(dot_cx, dot_cy),
                        radiusX: 2.5,
                        radiusY: 2.5,
                    },
                    &self.solid_brush,
                );
            }
        }

        // `+` New Tab pill button
        let nr = layout.new_tab_rect;
        let plus_hover = matches!(state.hover, HoverState::NewTab);
        if plus_hover {
            let prr = D2D1_ROUNDED_RECT {
                rect: to_rect_f(nr),
                radiusX: 6.0,
                radiusY: 6.0,
            };
            self.set_color(rgba(255, 255, 255, 0.075));
            self.dc.FillRoundedRectangle(&prr, &self.solid_brush);
        }
        self.set_color(if plus_hover {
            rgba(0xe6, 0xeb, 0xf2, 1.0)
        } else {
            rgba(0xca, 0xd2, 0xde, 0.50)
        });
        let pcx = nr.x + nr.w * 0.5;
        let pcy = nr.y + nr.h * 0.5;
        self.dc.DrawLine(
            pt(pcx, pcy - 4.0),
            pt(pcx, pcy + 4.0),
            &self.solid_brush,
            1.3,
            &self.round_stroke,
        );
        self.dc.DrawLine(
            pt(pcx - 4.0, pcy),
            pt(pcx + 4.0, pcy),
            &self.solid_brush,
            1.3,
            &self.round_stroke,
        );

        // Right-aligned minimal crisp vector window controls (`—`, `□/❐`, `×`)
        self.draw_win_button(
            layout.btn_min_rect,
            matches!(state.hover, HoverState::WinMin),
            false,
            |dc, brush, stroke, cx, cy| {
                dc.DrawLine(pt(cx - 3.75, cy + 0.25), pt(cx + 3.75, cy + 0.25), brush, 1.2, stroke);
            },
        );
        let is_max = state.maximized;
        self.draw_win_button(
            layout.btn_max_rect,
            matches!(state.hover, HoverState::WinMax),
            false,
            |dc, brush, stroke, cx, cy| {
                if !is_max {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 3.4,
                            top: cy - 3.4,
                            right: cx + 3.4,
                            bottom: cy + 3.4,
                        },
                        radiusX: 1.2,
                        radiusY: 1.2,
                    };
                    dc.DrawRoundedRectangle(&rr, brush, 1.2, None);
                } else {
                    let front = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 3.5,
                            top: cy - 2.2,
                            right: cx + 2.1,
                            bottom: cy + 3.4,
                        },
                        radiusX: 1.0,
                        radiusY: 1.0,
                    };
                    dc.DrawRoundedRectangle(&front, brush, 1.15, None);
                    // Back peek lines
                    dc.DrawLine(pt(cx - 1.8, cy - 2.2), pt(cx - 1.8, cy - 3.6), brush, 1.15, stroke);
                    dc.DrawLine(pt(cx - 1.8, cy - 3.6), pt(cx + 3.6, cy - 3.6), brush, 1.15, stroke);
                    dc.DrawLine(pt(cx + 3.6, cy - 3.6), pt(cx + 3.6, cy + 1.8), brush, 1.15, stroke);
                    dc.DrawLine(pt(cx + 3.6, cy + 1.8), pt(cx + 2.1, cy + 1.8), brush, 1.15, stroke);
                }
            },
        );
        self.draw_win_button(
            layout.btn_close_rect,
            matches!(state.hover, HoverState::WinClose),
            true,
            |dc, brush, stroke, cx, cy| {
                dc.DrawLine(pt(cx - 3.0, cy - 3.0), pt(cx + 3.0, cy + 3.0), brush, 1.25, stroke);
                dc.DrawLine(pt(cx + 3.0, cy - 3.0), pt(cx - 3.0, cy + 3.0), brush, 1.25, stroke);
            },
        );
    }

    unsafe fn draw_win_button<F>(&self, rect: Rect, hovered: bool, is_close: bool, draw_icon: F)
    where
        F: FnOnce(&ID2D1DeviceContext, &ID2D1SolidColorBrush, &ID2D1StrokeStyle, f32, f32),
    {
        if hovered {
            self.set_color(if is_close {
                rgba(232, 68, 86, 0.90)
            } else {
                rgba(255, 255, 255, 0.075)
            });
            self.dc.FillRectangle(&to_rect_f(rect), &self.solid_brush);
        }
        self.set_color(if hovered {
            rgba(255, 255, 255, 1.0)
        } else {
            rgba(212, 220, 232, 0.74)
        });
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        draw_icon(&self.dc, &self.solid_brush, &self.round_stroke, cx, cy);
    }

    unsafe fn draw_stage(&mut self, state: &RenderState<'_>) {
        let layout = state.layout;
        let active_pane_id = state
            .tabs
            .get(state.active_tab_idx)
            .map(|t| t.active_pane)
            .unwrap_or(0);

        for pane_layout in &layout.panes {
            let Some(session) = state.panes.get(&pane_layout.pane_id) else {
                continue;
            };
            let is_focused_pane = pane_layout.pane_id == active_pane_id;
            let dim_alpha = if layout.has_splits && !is_focused_pane {
                0.78
            } else {
                1.0
            };

            // Focused split top hairline (`inset 0 1px 0 rgba(140, 194, 245, 0.36)`)
            if layout.has_splits && is_focused_pane {
                self.set_color(rgba(140, 194, 245, 0.36));
                self.dc.DrawLine(
                    pt(pane_layout.outer_rect.x, pane_layout.outer_rect.y + 0.5),
                    pt(pane_layout.outer_rect.right(), pane_layout.outer_rect.y + 0.5),
                    &self.solid_brush,
                    1.0,
                    None,
                );
            }

            self.draw_pane(
                session,
                pane_layout,
                is_focused_pane && state.window_focused,
                dim_alpha,
                state.cursor_phase,
                state.now,
            );
        }

        // Split pane 1px glass dividers
        for div in &layout.dividers {
            let active = state.dragging_divider == Some(div.split_id)
                || matches!(state.hover, HoverState::Divider(id) if id == div.split_id);
            self.set_color(if active {
                rgba(140, 194, 245, 0.62)
            } else {
                rgba(255, 255, 255, 0.085)
            });
            match div.dir {
                SplitDir::Vertical => {
                    let x = div.line_rect.x + 0.5;
                    self.dc.DrawLine(
                        pt(x, div.line_rect.y),
                        pt(x, div.line_rect.bottom()),
                        &self.solid_brush,
                        1.0,
                        None,
                    );
                }
                SplitDir::Horizontal => {
                    let y = div.line_rect.y + 0.5;
                    self.dc.DrawLine(
                        pt(div.line_rect.x, y),
                        pt(div.line_rect.right(), y),
                        &self.solid_brush,
                        1.0,
                        None,
                    );
                }
            }
        }
    }

    unsafe fn draw_pane(
        &mut self,
        session: &PaneSession,
        pane_layout: &PaneLayout,
        draw_cursor_active: bool,
        dim_alpha: f32,
        cursor_phase: f32,
        now: Instant,
    ) {
        let clip_rect = to_rect_f(pane_layout.content_rect);
        self.dc
            .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_ALIASED);

        let cw = self.term_formats.metrics.cell_w;
        let ch = self.term_formats.metrics.cell_h;
        let ox = pane_layout.content_rect.x;
        let oy = pane_layout.content_rect.y;

        // Ultra-fast (<15us) snapshot of ONLY the visible viewport rows so we IMMEDIATELY
        // release `session.term.lock()` before calling Direct2D/DirectWrite!
        // Result: PTY reader thread NEVER stalls on GPU/VSync even during 1M-line floods.
        let (screen_lines, cols, display_offset, history_size, selection, cursor) = {
            let Ok(term) = session.term.lock() else {
                self.dc.PopAxisAlignedClip();
                return;
            };
            let content = term.renderable_content();
            let grid = term.grid();
            let sl = grid.screen_lines();
            let c_cnt = grid.columns();
            let d_off = content.display_offset;
            let hist = grid.history_size();
            let sel = content.selection;
            let cur = content.cursor;
            let colors = content.colors;

            self.snap_cells.clear();
            self.snap_extra.clear();
            self.snap_cells.reserve(sl * c_cnt);
            for vp_row in 0..sl {
                let line = Line(vp_row as i32 - d_off as i32);
                let row = &grid[line];
                for col_i in 0..c_cnt {
                    let cell = &row[Column(col_i)];
                    let is_inv = cell.flags.contains(Flags::INVERSE);
                    let bg = if is_inv {
                        Some(resolve_color(cell.fg, colors, cell.flags, true, dim_alpha))
                    } else if cell.bg != Color::Named(NamedColor::Background) {
                        Some(resolve_color(cell.bg, colors, Flags::empty(), false, dim_alpha))
                    } else {
                        None
                    };
                    let fg = if is_inv {
                        if cell.bg == Color::Named(NamedColor::Background) {
                            rgba(0x18, 0x1a, 0x1e, dim_alpha)
                        } else {
                            resolve_color(cell.bg, colors, Flags::empty(), false, dim_alpha)
                        }
                    } else {
                        resolve_color(cell.fg, colors, cell.flags, true, dim_alpha)
                    };
                    let idx_in_snap = self.snap_cells.len();
                    let has_extra = if let Some(zw) = cell.zerowidth() {
                        if !zw.is_empty() {
                            self.snap_extra.push((idx_in_snap, zw.to_vec()));
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    self.snap_cells.push(SnapCell {
                        c: cell.c,
                        fg,
                        bg,
                        flags: cell.flags,
                        has_extra,
                    });
                }
            }
            (sl, c_cnt, d_off, hist, sel, cur)
        };

        // Pre-index visible search matches by viewport row
        let mut row_matches: Vec<(usize, usize, usize, bool)> = Vec::new();
        if !session.search_matches.is_empty() {
            for (idx, m) in session.search_matches.iter().enumerate() {
                let vp_row = m.line.0 + display_offset as i32;
                if vp_row >= 0 && (vp_row as usize) < screen_lines {
                    let is_act = session.active_match == Some(idx);
                    row_matches.push((vp_row as usize, m.start_col, m.end_col, is_act));
                }
            }
        }

        // Draw row by row completely lock-free from `self.snap_cells`
        for vp_row in 0..screen_lines {
            let line = Line(vp_row as i32 - display_offset as i32);
            let row_base = vp_row * cols;
            let y = oy + vp_row as f32 * ch;

            // Pass 1: Coalesced non-default cell backgrounds
            let mut bg_col = 0usize;
            while bg_col < cols {
                if let Some(color) = self.snap_cells[row_base + bg_col].bg {
                    let mut end = bg_col + 1;
                    while end < cols && self.snap_cells[row_base + end].bg == Some(color) {
                        end += 1;
                    }
                    self.set_color(color);
                    self.dc.FillRectangle(
                        &D2D_RECT_F {
                            left: ox + bg_col as f32 * cw,
                            top: y,
                            right: ox + end as f32 * cw,
                            bottom: y + ch,
                        },
                        &self.solid_brush,
                    );
                    bg_col = end;
                } else {
                    bg_col += 1;
                }
            }

            // Pass 1b: Selection range highlight (`rgba(91, 133, 170, 0.35)`)
            if let Some(sel) = selection {
                if line >= sel.start.line && line <= sel.end.line {
                    let sc = if line == sel.start.line || sel.is_block {
                        sel.start.column.0
                    } else {
                        0
                    };
                    let ec = if line == sel.end.line || sel.is_block {
                        (sel.end.column.0 + 1).min(cols)
                    } else {
                        cols
                    };
                    if sc < ec {
                        self.set_color(rgba(91, 133, 170, 0.35 * dim_alpha));
                        self.dc.FillRectangle(
                            &D2D_RECT_F {
                                left: ox + sc as f32 * cw,
                                top: y,
                                right: ox + ec as f32 * cw,
                                bottom: y + ch,
                            },
                            &self.solid_brush,
                        );
                    }
                }
            }

            // Pass 1c: Search highlights
            for &(r, sc, ec, is_active) in &row_matches {
                if r == vp_row && sc < ec {
                    let r_box = D2D_RECT_F {
                        left: ox + sc as f32 * cw,
                        top: y,
                        right: ox + ec as f32 * cw,
                        bottom: y + ch,
                    };
                    self.set_color(if is_active {
                        rgba(229, 192, 123, 0.52)
                    } else {
                        rgba(122, 162, 247, 0.28)
                    });
                    self.dc.FillRectangle(&r_box, &self.solid_brush);
                }
            }

            // Pass 2: Batched Foreground Text Runs + Crisp Pixel-Snapped Box-Drawing Geometry
            let mut c = 0usize;
            while c < cols {
                let cell = self.snap_cells[row_base + c];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN)
                {
                    c += 1;
                    continue;
                }

                let ch_val = cell.c;
                if ch_val == ' ' && !cell.flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) {
                    c += 1;
                    continue;
                }

                let fg = cell.fg;

                if is_custom_box_char(ch_val) {
                    self.set_color(fg);
                    self.draw_box_char(ch_val, ox + c as f32 * cw, y, cw, ch);
                    c += 1;
                    continue;
                }

                let style_flags = cell.flags & (Flags::BOLD | Flags::ITALIC);
                let is_ascii_fast = ch_val.is_ascii()
                    && !ch_val.is_ascii_control()
                    && !cell.has_extra
                    && !cell.flags.contains(Flags::WIDE_CHAR);

                if is_ascii_fast {
                    let run_start = c;
                    self.utf16_buf.clear();
                    while c < cols {
                        let nc = self.snap_cells[row_base + c];
                        if nc
                            .flags
                            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN | Flags::WIDE_CHAR)
                        {
                            break;
                        }
                        if !nc.c.is_ascii() || nc.c.is_ascii_control() || nc.has_extra {
                            break;
                        }
                        if (nc.flags & (Flags::BOLD | Flags::ITALIC)) != style_flags {
                            break;
                        }
                        if nc.c != ' ' && nc.fg != fg {
                            break;
                        }
                        self.utf16_buf.push(nc.c as u16);
                        c += 1;
                    }
                    while self.utf16_buf.last() == Some(&(b' ' as u16)) {
                        self.utf16_buf.pop();
                    }
                    if !self.utf16_buf.is_empty() {
                        let baseline = self.term_formats.metrics.baseline;
                        let font_em = self.term_formats.metrics.font_size;
                        self.set_color(fg);

                        let face_cache = match (
                            style_flags.contains(Flags::BOLD),
                            style_flags.contains(Flags::ITALIC),
                        ) {
                            (false, false) => self.term_formats.face_regular.as_ref(),
                            (true, false) => self.term_formats.face_bold.as_ref(),
                            (false, true) => self.term_formats.face_italic.as_ref(),
                            (true, true) => self.term_formats.face_bold_italic.as_ref(),
                        };

                        if let Some(cache) = face_cache {
                            // Ultra-fast GPU path: DrawGlyphRun directly from pre-resolved ASCII glyph table
                            // (ZERO per-frame IDWriteTextLayout, shaping, or font-fallback overhead!)
                            self.glyph_indices_buf.clear();
                            for &code in &self.utf16_buf {
                                let idx = (code as usize).saturating_sub(0x20).min(94);
                                self.glyph_indices_buf.push(cache.ascii_glyphs[idx]);
                            }
                            let count = self.glyph_indices_buf.len();
                            if self.glyph_advances_buf.len() < count {
                                self.glyph_advances_buf.resize(count, cw);
                            } else {
                                // Ensure advances match current zoom `cw`
                                for a in &mut self.glyph_advances_buf[..count] {
                                    *a = cw;
                                }
                            }
                            let glyph_run = DWRITE_GLYPH_RUN {
                                fontFace: std::mem::ManuallyDrop::new(Some(cache.face.clone())),
                                fontEmSize: font_em,
                                glyphCount: count as u32,
                                glyphIndices: self.glyph_indices_buf.as_ptr(),
                                glyphAdvances: self.glyph_advances_buf.as_ptr(),
                                glyphOffsets: std::ptr::null(),
                                isSideways: false.into(),
                                bidiLevel: 0,
                            };
                            self.dc.DrawGlyphRun(
                                pt(ox + run_start as f32 * cw, y + baseline),
                                &glyph_run,
                                None,
                                &self.solid_brush,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                            let mut gr = glyph_run;
                            std::mem::ManuallyDrop::drop(&mut gr.fontFace);
                        } else {
                            let fmt = self.pick_term_format(style_flags);
                            let draw_rect = D2D_RECT_F {
                                left: ox + run_start as f32 * cw,
                                top: y,
                                right: ox + (run_start + self.utf16_buf.len() + 2) as f32 * cw,
                                bottom: y + ch + 4.0,
                            };
                            self.dc.DrawText(
                                &self.utf16_buf,
                                fmt,
                                &draw_rect,
                                &self.solid_brush,
                                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }

                    for ucol in run_start..c {
                        let uc = self.snap_cells[row_base + ucol];
                        if uc.flags.intersects(Flags::ALL_UNDERLINES) {
                            self.set_color(fg);
                            let ux = ox + ucol as f32 * cw;
                            let uy = y + ch - 2.0;
                            self.dc.DrawLine(pt(ux, uy), pt(ux + cw, uy), &self.solid_brush, 1.0, None);
                        }
                        if uc.flags.contains(Flags::STRIKEOUT) {
                            self.set_color(fg);
                            let ux = ox + ucol as f32 * cw;
                            let uy = y + ch * 0.52;
                            self.dc.DrawLine(pt(ux, uy), pt(ux + cw, uy), &self.solid_brush, 1.0, None);
                        }
                    }
                } else {
                    let span_cols = if cell.flags.contains(Flags::WIDE_CHAR) {
                        2.0
                    } else {
                        1.0
                    };
                    self.utf16_buf.clear();
                    let mut tmp = [0u16; 2];
                    self.utf16_buf.extend_from_slice(ch_val.encode_utf16(&mut tmp));
                    if cell.has_extra {
                        let snap_idx = row_base + c;
                        if let Some((_, extra_chars)) =
                            self.snap_extra.iter().find(|(i, _)| *i == snap_idx)
                        {
                            for &ech in extra_chars {
                                self.utf16_buf.extend_from_slice(ech.encode_utf16(&mut tmp));
                            }
                        }
                    }
                    // Route geometric / enclosed / math symbols (`◤◀⟨Ⓢ⟩`) strictly to Noto Sans Symbols 2
                    // matching `src/styles.css` unicode-range so FiraCode's tiny geometric shapes never override them!
                    let fmt = if is_noto_symbols2_char(ch_val) {
                        &self.term_formats.noto_sym
                    } else {
                        self.pick_term_format(style_flags)
                    };
                    self.set_color(fg);
                    let cell_x = ox + c as f32 * cw;
                    let y_nudge = if ch_val == '◤' { 1.2 } else { 0.0 };
                    let draw_rect = D2D_RECT_F {
                        left: cell_x,
                        top: y + y_nudge,
                        right: cell_x + cw * (span_cols + 1.0),
                        bottom: y + ch + 4.0,
                    };
                    self.dc.DrawText(
                        &self.utf16_buf,
                        fmt,
                        &draw_rect,
                        &self.solid_brush,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                    if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                        let uy = y + ch - 2.0;
                        self.dc.DrawLine(
                            pt(cell_x, uy),
                            pt(cell_x + cw * span_cols, uy),
                            &self.solid_brush,
                            1.0,
                            None,
                        );
                    }
                    c += 1;
                }
            }

            // Ctrl+Hover link underline
            if let Some(ref link) = session.hovered_link {
                if link.row == vp_row && link.start_col < link.end_col {
                    self.set_color(rgba(140, 194, 245, 0.85));
                    let lx1 = ox + link.start_col as f32 * cw;
                    let lx2 = ox + link.end_col as f32 * cw;
                    let ly = y + ch - 1.5;
                    self.dc
                        .DrawLine(pt(lx1, ly), pt(lx2, ly), &self.solid_brush, 1.0, None);
                }
            }
        }

        // Pass 3: Premium Redesigned Slim Luminous Slate-Ice Bar (Beam) Cursor (plus Block/Underline TUI)
        if draw_cursor_active && cursor.shape != CursorShape::Hidden {
            let vp_line = cursor.point.line.0 + display_offset as i32;
            if vp_line >= 0 && (vp_line as usize) < screen_lines {
                let cx = ox + cursor.point.column.0 as f32 * cw;
                let cy = oy + vp_line as f32 * ch;
                // Smooth breathing opacity curve (`1.0 -> 0.16 -> 1.0`, matching CSS keyframes)
                let breathe = compute_breathe_opacity(cursor_phase);

                match cursor.shape {
                    CursorShape::Beam => {
                        let top = cy + ch * 0.13;
                        let bottom = cy + ch * 0.87;
                        // Subtle outer slate-ice glow (`0 0 6px rgba(126, 174, 217, 0.55)`)
                        let glow2 = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - 2.5,
                                top: top - 1.5,
                                right: cx + 4.5,
                                bottom: bottom + 1.5,
                            },
                            radiusX: 3.5,
                            radiusY: 3.5,
                        };
                        self.set_color(rgba(126, 174, 217, 0.14 * breathe));
                        self.dc.FillRoundedRectangle(&glow2, &self.solid_brush);

                        let glow1 = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx - 1.0,
                                top: top - 0.5,
                                right: cx + 3.0,
                                bottom: bottom + 0.5,
                            },
                            radiusX: 2.0,
                            radiusY: 2.0,
                        };
                        self.set_color(rgba(126, 174, 217, 0.28 * breathe));
                        self.dc.FillRoundedRectangle(&glow1, &self.solid_brush);

                        // Crisp 2px rounded pill with cached vertical `#c2e0fa -> #7eaed9` gradient
                        let pill = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: cx,
                                top,
                                right: cx + 2.0,
                                bottom,
                            },
                            radiusX: 1.5,
                            radiusY: 1.5,
                        };
                        if let Some(ref br) = self.cursor_brush {
                            br.SetStartPoint(pt(cx, top));
                            br.SetEndPoint(pt(cx, bottom));
                            br.SetOpacity(breathe);
                            self.dc.FillRoundedRectangle(&pill, br);
                        } else {
                            self.set_color(rgba(0x9a, 0xc5, 0xee, breathe));
                            self.dc.FillRoundedRectangle(&pill, &self.solid_brush);
                        }
                    }
                    CursorShape::Block | CursorShape::HollowBlock => {
                        let rect = D2D_RECT_F {
                            left: cx,
                            top: cy,
                            right: cx + cw,
                            bottom: cy + ch,
                        };
                        if cursor.shape == CursorShape::HollowBlock {
                            self.set_color(rgba(0x9a, 0xc5, 0xee, 0.85));
                            self.dc.DrawRectangle(&rect, &self.solid_brush, 1.2, None);
                        } else {
                            self.set_color(rgba(0x9a, 0xc5, 0xee, 0.82 * breathe));
                            self.dc.FillRectangle(&rect, &self.solid_brush);
                        }
                    }
                    CursorShape::Underline => {
                        let rect = D2D_RECT_F {
                            left: cx,
                            top: cy + ch - 2.0,
                            right: cx + cw,
                            bottom: cy + ch,
                        };
                        self.set_color(rgba(0x9a, 0xc5, 0xee, breathe));
                        self.dc.FillRectangle(&rect, &self.solid_brush);
                    }
                    CursorShape::Hidden => {}
                }
            }
        }

        // Pass 4: Auto-hiding 7px overlay scrollbar
        if history_size > 0 {
            let show_alpha = if let Some(last) = session.last_scroll_at {
                let elapsed = now.saturating_duration_since(last).as_secs_f32();
                if elapsed < 0.9 {
                    1.0
                } else if elapsed < 1.15 {
                    1.0 - (elapsed - 0.9) / 0.25
                } else {
                    0.0
                }
            } else if display_offset > 0 {
                0.75
            } else {
                0.0
            };

            if show_alpha > 0.02 {
                let total = (history_size + screen_lines) as f32;
                let track_h = pane_layout.content_rect.h;
                let thumb_h = ((screen_lines as f32 / total) * track_h).clamp(24.0, track_h);
                let frac = 1.0 - (display_offset as f32 / history_size as f32);
                let thumb_y = pane_layout.content_rect.y + frac * (track_h - thumb_h);
                let thumb_x = pane_layout.content_rect.right() - SCROLLBAR_W - 1.0;

                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: thumb_x,
                        top: thumb_y,
                        right: thumb_x + SCROLLBAR_W - 1.0,
                        bottom: thumb_y + thumb_h,
                    },
                    radiusX: 3.5,
                    radiusY: 3.5,
                };
                self.set_color(rgba(145, 154, 168, 0.42 * show_alpha));
                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
            }
        }

        self.dc.PopAxisAlignedClip();
    }

    #[inline]
    fn pick_term_format(&self, flags: Flags) -> &IDWriteTextFormat {
        let bold = flags.contains(Flags::BOLD);
        let italic = flags.contains(Flags::ITALIC);
        match (bold, italic) {
            (false, false) => &self.term_formats.regular,
            (true, false) => &self.term_formats.bold,
            (false, true) => &self.term_formats.italic,
            (true, true) => &self.term_formats.bold_italic,
        }
    }

    /// Custom razor-sharp pixel-snapped vector geometry for box-drawing characters
    /// using filled rectangles with integer cell edges so `┏━` and `┗━` join with
    /// ZERO subpixel seam and match original Fira Code heavy spine alignment!
    unsafe fn draw_box_char(&self, ch: char, x: f32, y: f32, cw: f32, ch_h: f32) {
        let x0 = x.floor();
        let x1 = (x + cw).ceil();
        let y0 = y.floor();
        let y1 = (y + ch_h).ceil();
        let mx = (x + cw * 0.5).round();
        // Align horizontal bar with capital-letter / symbol midline (matches Fira Code + `◤` wing!)
        let my = (y + ch_h * 0.42).round();
        let light = 1.3_f32;
        let heavy = 2.4_f32;

        // (left, right, up, down) bar thicknesses (0.0 = absent)
        let (l, r, u, d) = match ch {
            '─' => (light, light, 0.0, 0.0),
            '━' => (heavy, heavy, 0.0, 0.0),
            '│' => (0.0, 0.0, light, light),
            '┃' => (0.0, 0.0, heavy, heavy),
            '┌' => (0.0, light, 0.0, light),
            '┏' => (0.0, heavy, 0.0, heavy),
            '┐' => (light, 0.0, 0.0, light),
            '┓' => (heavy, 0.0, 0.0, heavy),
            '└' => (0.0, light, light, 0.0),
            '┗' => (0.0, heavy, heavy, 0.0),
            '┘' => (light, 0.0, light, 0.0),
            '┛' => (heavy, 0.0, heavy, 0.0),
            '├' => (0.0, light, light, light),
            '┣' => (0.0, heavy, heavy, heavy),
            '┤' => (light, 0.0, light, light),
            '┫' => (heavy, 0.0, heavy, heavy),
            '┬' => (light, light, 0.0, light),
            '┳' => (heavy, heavy, 0.0, heavy),
            '┴' => (light, light, light, 0.0),
            '┻' => (heavy, heavy, heavy, 0.0),
            '┼' => (light, light, light, light),
            '╋' => (heavy, heavy, heavy, heavy),
            _ => return,
        };

        let half_h = (l.max(r) * 0.5).max(0.5);
        let half_v = (u.max(d) * 0.5).max(0.5);

        if l > 0.0 {
            self.dc.FillRectangle(
                &D2D_RECT_F {
                    left: x0,
                    top: my - l * 0.5,
                    right: mx + half_v,
                    bottom: my + l * 0.5,
                },
                &self.solid_brush,
            );
        }
        if r > 0.0 {
            self.dc.FillRectangle(
                &D2D_RECT_F {
                    left: mx - half_v,
                    top: my - r * 0.5,
                    right: x1,
                    bottom: my + r * 0.5,
                },
                &self.solid_brush,
            );
        }
        if u > 0.0 {
            self.dc.FillRectangle(
                &D2D_RECT_F {
                    left: mx - u * 0.5,
                    top: y0,
                    right: mx + u * 0.5,
                    bottom: my + half_h,
                },
                &self.solid_brush,
            );
        }
        if d > 0.0 {
            self.dc.FillRectangle(
                &D2D_RECT_F {
                    left: mx - d * 0.5,
                    top: my - half_h,
                    right: mx + d * 0.5,
                    bottom: y1,
                },
                &self.solid_brush,
            );
        }
    }

    unsafe fn draw_glass_card(&self, rect: Rect) {
        let shadow = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.x - 1.0,
                top: rect.y + 4.0,
                right: rect.right() + 1.0,
                bottom: rect.bottom() + 6.0,
            },
            radiusX: 10.0,
            radiusY: 10.0,
        };
        self.set_color(rgba(0, 0, 0, 0.36));
        self.dc.FillRoundedRectangle(&shadow, &self.solid_brush);

        let card = D2D1_ROUNDED_RECT {
            rect: to_rect_f(rect),
            radiusX: 8.0,
            radiusY: 8.0,
        };
        self.set_color(rgba(22, 24, 29, 0.96));
        self.dc.FillRoundedRectangle(&card, &self.solid_brush);

        let border = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.x + 0.5,
                top: rect.y + 0.5,
                right: rect.right() - 0.5,
                bottom: rect.bottom() - 0.5,
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        self.set_color(rgba(255, 255, 255, 0.11));
        self.dc
            .DrawRoundedRectangle(&border, &self.solid_brush, 1.0, None);
    }

    unsafe fn draw_search_overlay(&mut self, state: &RenderState<'_>) {
        let l = state.layout;
        self.draw_glass_card(l.search_bar_rect);

        // Input text or placeholder
        let is_empty = state.search.query.is_empty();
        let display_text = if is_empty {
            "Find in scrollback..."
        } else {
            state.search.query
        };
        self.set_color(if is_empty {
            rgba(202, 210, 222, 0.45)
        } else {
            rgba(230, 235, 242, 1.0)
        });
        self.utf16_buf.clear();
        self.utf16_buf.extend(display_text.encode_utf16());
        self.dc.DrawText(
            &self.utf16_buf,
            &self.ui_mono_fmt,
            &to_rect_f(l.search_input_rect),
            &self.solid_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Match count badge
        if !state.search.query.is_empty() {
            let count_str = if state.search.total_matches == 0 {
                "0/0".to_string()
            } else {
                let cur = state.search.active_idx.map(|i| i + 1).unwrap_or(1);
                format!("{cur}/{}", state.search.total_matches)
            };
            self.set_color(rgba(202, 210, 222, 0.58));
            self.utf16_buf.clear();
            self.utf16_buf.extend(count_str.encode_utf16());
            let cnt_rect = D2D_RECT_F {
                left: l.search_input_rect.right(),
                top: l.search_bar_rect.y,
                right: l.search_case_rect.x - 4.0,
                bottom: l.search_bar_rect.bottom(),
            };
            self.dc.DrawText(
                &self.utf16_buf,
                &self.ui_tag_fmt,
                &cnt_rect,
                &self.solid_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        // Buttons: Aa, .*, ↑, ↓, ×
        self.draw_overlay_pill_btn(
            l.search_case_rect,
            "Aa",
            state.search.case_sensitive,
            matches!(state.hover, HoverState::SearchCase),
        );
        self.draw_overlay_pill_btn(
            l.search_regex_rect,
            ".*",
            state.search.regex,
            matches!(state.hover, HoverState::SearchRegex),
        );
        self.draw_overlay_pill_btn(
            l.search_prev_rect,
            "↑",
            false,
            matches!(state.hover, HoverState::SearchPrev),
        );
        self.draw_overlay_pill_btn(
            l.search_next_rect,
            "↓",
            false,
            matches!(state.hover, HoverState::SearchNext),
        );
        self.draw_overlay_pill_btn(
            l.search_close_rect,
            "×",
            false,
            matches!(state.hover, HoverState::SearchClose),
        );
    }

    unsafe fn draw_overlay_pill_btn(&mut self, rect: Rect, label: &str, active: bool, hover: bool) {
        let rr = D2D1_ROUNDED_RECT {
            rect: to_rect_f(rect),
            radiusX: 5.0,
            radiusY: 5.0,
        };
        if active {
            self.set_color(rgba(91, 133, 170, 0.28));
            self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
            self.set_color(rgba(91, 133, 170, 0.55));
            self.dc.DrawRoundedRectangle(&rr, &self.solid_brush, 1.0, None);
        } else if hover {
            self.set_color(rgba(255, 255, 255, 0.08));
            self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
        }
        self.set_color(if active {
            rgba(255, 255, 255, 1.0)
        } else if hover {
            rgba(230, 235, 242, 1.0)
        } else {
            rgba(202, 210, 222, 0.62)
        });
        self.utf16_buf.clear();
        self.utf16_buf.extend(label.encode_utf16());
        self.dc.DrawText(
            &self.utf16_buf,
            &self.ui_small_fmt,
            &to_rect_f(rect),
            &self.solid_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    unsafe fn draw_profile_menu(&mut self, state: &RenderState<'_>) {
        let items = state.profile_menu.items;
        let base = state.profile_menu.origin;
        let total_h = compute_profile_menu_height(items);
        let menu_rect = Rect::new(base.x, base.y, base.w, total_h);
        self.draw_glass_card(menu_rect);

        let mut y = menu_rect.y + 4.0;
        for (idx, item) in items.iter().enumerate() {
            if item.divider_before {
                y += 3.0;
                self.set_color(rgba(255, 255, 255, 0.08));
                self.dc.DrawLine(
                    pt(menu_rect.x + 8.0, y + 0.5),
                    pt(menu_rect.right() - 8.0, y + 0.5),
                    &self.solid_brush,
                    1.0,
                    None,
                );
                y += 4.0;
            }
            let row_rect = Rect::new(menu_rect.x + 4.0, y, menu_rect.w - 8.0, 25.0);
            let is_submenu_trigger = matches!(item.kind, crate::layout::ProfileMenuItemKind::EffectsSubmenu);
            let is_highlighted = item.enabled
                && (matches!(state.hover, HoverState::ProfileItem(i) if i == idx)
                    || (is_submenu_trigger && state.profile_menu.submenu_open));
            if is_highlighted {
                let rr = D2D1_ROUNDED_RECT {
                    rect: to_rect_f(row_rect),
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                self.set_color(rgba(255, 255, 255, 0.085));
                self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
            }

            // Label (use full row width when no shortcut tag is present)
            self.set_color(if item.enabled {
                rgba(230, 235, 242, 0.96)
            } else {
                rgba(202, 210, 222, 0.34)
            });
            self.utf16_buf.clear();
            self.utf16_buf.extend(item.label.encode_utf16());
            let right_pad = if item.tag.is_empty() {
                10.0
            } else if is_submenu_trigger {
                108.0
            } else {
                78.0
            };
            let lbl_rect = D2D_RECT_F {
                left: row_rect.x + 10.0,
                top: row_rect.y,
                right: (row_rect.right() - right_pad).max(row_rect.x + 60.0),
                bottom: row_rect.bottom(),
            };
            self.dc.DrawText(
                &self.utf16_buf,
                &self.ui_menu_fmt,
                &lbl_rect,
                &self.solid_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Right shortcut / tag (slate-ice accent on active submenu trigger)
            if !item.tag.is_empty() {
                self.set_color(if is_submenu_trigger {
                    rgba(140, 194, 245, 0.85)
                } else if item.enabled {
                    rgba(202, 210, 222, 0.48)
                } else {
                    rgba(202, 210, 222, 0.24)
                });
                self.utf16_buf.clear();
                self.utf16_buf.extend(item.tag.encode_utf16());
                let tag_rect = D2D_RECT_F {
                    left: row_rect.x + 10.0,
                    top: row_rect.y,
                    right: row_rect.right() - 10.0,
                    bottom: row_rect.bottom(),
                };
                self.dc.DrawText(
                    &self.utf16_buf,
                    &self.ui_tag_fmt,
                    &tag_rect,
                    &self.solid_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            y += 26.0;
        }

        // Cascading frosted-glass Minimize Effects submenu card
        if state.profile_menu.submenu_open && !state.profile_menu.submenu_items.is_empty() {
            let sub_items = state.profile_menu.submenu_items;
            let sub_base = state.profile_menu.submenu_origin;
            let sub_h = compute_profile_menu_height(sub_items);
            let sub_rect = Rect::new(sub_base.x, sub_base.y, sub_base.w, sub_h);
            self.draw_glass_card(sub_rect);

            let mut sy = sub_rect.y + 4.0;
            for (idx, item) in sub_items.iter().enumerate() {
                if item.divider_before {
                    sy += 3.0;
                    self.set_color(rgba(255, 255, 255, 0.08));
                    self.dc.DrawLine(
                        pt(sub_rect.x + 8.0, sy + 0.5),
                        pt(sub_rect.right() - 8.0, sy + 0.5),
                        &self.solid_brush,
                        1.0,
                        None,
                    );
                    sy += 4.0;
                }
                let row_rect = Rect::new(sub_rect.x + 4.0, sy, sub_rect.w - 8.0, 25.0);
                let is_selected = matches!(
                    &item.kind,
                    crate::layout::ProfileMenuItemKind::MinimizeEffect(id)
                        if id == state.profile_menu.active_effect_id
                );
                let is_hov = matches!(state.hover, HoverState::SubmenuItem(i) if i == idx);
                if is_hov {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: to_rect_f(row_rect),
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    self.set_color(rgba(255, 255, 255, 0.085));
                    self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
                } else if is_selected {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: to_rect_f(row_rect),
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    self.set_color(rgba(140, 194, 245, 0.10));
                    self.dc.FillRoundedRectangle(&rr, &self.solid_brush);
                }

                // Crisp vector checkmark `✓` in slate-ice for the active effect
                if is_selected {
                    let cx = row_rect.x + 9.0;
                    let cy = row_rect.y + row_rect.h * 0.5;
                    self.set_color(rgba(140, 194, 245, 1.0));
                    self.dc.DrawLine(
                        pt(cx, cy + 0.2),
                        pt(cx + 2.8, cy + 3.0),
                        &self.solid_brush,
                        1.45,
                        &self.round_stroke,
                    );
                    self.dc.DrawLine(
                        pt(cx + 2.8, cy + 3.0),
                        pt(cx + 8.0, cy - 3.0),
                        &self.solid_brush,
                        1.45,
                        &self.round_stroke,
                    );
                }

                // Effect label (offset past 22px checkmark gutter)
                self.set_color(if is_selected {
                    rgba(255, 255, 255, 1.0)
                } else {
                    rgba(230, 235, 242, 0.92)
                });
                self.utf16_buf.clear();
                self.utf16_buf.extend(item.label.encode_utf16());
                let lbl_rect = D2D_RECT_F {
                    left: row_rect.x + 23.0,
                    top: row_rect.y,
                    right: row_rect.right() - 68.0,
                    bottom: row_rect.bottom(),
                };
                self.dc.DrawText(
                    &self.utf16_buf,
                    &self.ui_menu_fmt,
                    &lbl_rect,
                    &self.solid_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );

                // Vibe tag on right
                if !item.tag.is_empty() {
                    self.set_color(if is_selected {
                        rgba(140, 194, 245, 0.78)
                    } else {
                        rgba(202, 210, 222, 0.44)
                    });
                    self.utf16_buf.clear();
                    self.utf16_buf.extend(item.tag.encode_utf16());
                    let tag_rect = D2D_RECT_F {
                        left: row_rect.x + 23.0,
                        top: row_rect.y,
                        right: row_rect.right() - 10.0,
                        bottom: row_rect.bottom(),
                    };
                    self.dc.DrawText(
                        &self.utf16_buf,
                        &self.ui_tag_fmt,
                        &tag_rect,
                        &self.solid_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }

                sy += 26.0;
            }
        }
    }

    unsafe fn draw_busy_confirm(&mut self, state: &RenderState<'_>) {
        let l = state.layout;
        self.draw_glass_card(l.busy_confirm_rect);

        self.set_color(rgba(230, 235, 242, 0.96));
        self.utf16_buf.clear();
        self.utf16_buf.extend(state.busy_confirm.message.encode_utf16());
        let msg_rect = D2D_RECT_F {
            left: l.busy_confirm_rect.x + 14.0,
            top: l.busy_confirm_rect.y,
            right: l.busy_close_rect.x - 8.0,
            bottom: l.busy_confirm_rect.bottom(),
        };
        self.dc.DrawText(
            &self.utf16_buf,
            &self.ui_menu_fmt,
            &msg_rect,
            &self.solid_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Close (danger) button
        let close_rr = D2D1_ROUNDED_RECT {
            rect: to_rect_f(l.busy_close_rect),
            radiusX: 5.0,
            radiusY: 5.0,
        };
        let close_hov = matches!(state.hover, HoverState::BusyClose);
        self.set_color(if close_hov {
            rgba(224, 82, 82, 0.42)
        } else {
            rgba(224, 82, 82, 0.24)
        });
        self.dc.FillRoundedRectangle(&close_rr, &self.solid_brush);
        self.set_color(rgba(224, 82, 82, 0.55));
        self.dc
            .DrawRoundedRectangle(&close_rr, &self.solid_brush, 1.0, None);
        self.set_color(rgba(0xff, 0xd5, 0xd5, 1.0));
        self.utf16_buf.clear();
        self.utf16_buf.extend("Close".encode_utf16());
        self.dc.DrawText(
            &self.utf16_buf,
            &self.ui_small_fmt,
            &to_rect_f(l.busy_close_rect),
            &self.solid_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Keep button
        let keep_rr = D2D1_ROUNDED_RECT {
            rect: to_rect_f(l.busy_cancel_rect),
            radiusX: 5.0,
            radiusY: 5.0,
        };
        let keep_hov = matches!(state.hover, HoverState::BusyCancel);
        self.set_color(if keep_hov {
            rgba(255, 255, 255, 0.13)
        } else {
            rgba(255, 255, 255, 0.06)
        });
        self.dc.FillRoundedRectangle(&keep_rr, &self.solid_brush);
        self.set_color(rgba(255, 255, 255, 0.12));
        self.dc
            .DrawRoundedRectangle(&keep_rr, &self.solid_brush, 1.0, None);
        self.set_color(rgba(230, 235, 242, 0.96));
        self.utf16_buf.clear();
        self.utf16_buf.extend("Keep".encode_utf16());
        self.dc.DrawText(
            &self.utf16_buf,
            &self.ui_small_fmt,
            &to_rect_f(l.busy_cancel_rect),
            &self.solid_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

pub fn compute_profile_menu_height(items: &[ProfileMenuItem]) -> f32 {
    let mut h = 8.0;
    for item in items {
        if item.divider_before {
            h += 7.0;
        }
        h += 26.0;
    }
    h
}

pub fn profile_menu_item_y(items: &[ProfileMenuItem], menu_origin: Rect, target_idx: usize) -> f32 {
    let mut y = menu_origin.y + 4.0;
    for (idx, item) in items.iter().enumerate() {
        if item.divider_before {
            y += 7.0;
        }
        if idx == target_idx {
            return y;
        }
        y += 26.0;
    }
    menu_origin.y
}

pub fn hit_test_profile_menu(items: &[ProfileMenuItem], menu_origin: Rect, px: f32, py: f32) -> Option<usize> {
    let total_h = compute_profile_menu_height(items);
    let bounds = Rect::new(menu_origin.x, menu_origin.y, menu_origin.w, total_h);
    if !bounds.contains(px, py) {
        return None;
    }
    let mut y = bounds.y + 4.0;
    for (idx, item) in items.iter().enumerate() {
        if item.divider_before {
            y += 7.0;
        }
        let row_rect = Rect::new(bounds.x + 4.0, y, bounds.w - 8.0, 25.0);
        if row_rect.contains(px, py) {
            return Some(idx);
        }
        y += 26.0;
    }
    None
}

#[inline]
fn is_noto_symbols2_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x2460..=0x24FF).contains(&cp)
        || (0x25A0..=0x27FF).contains(&cp)
        || (0x2900..=0x2BFF).contains(&cp)
}

#[inline]
fn is_custom_box_char(ch: char) -> bool {
    matches!(
        ch,
        '─' | '━'
            | '│'
            | '┃'
            | '┌'
            | '┏'
            | '┐'
            | '┓'
            | '└'
            | '┗'
            | '┘'
            | '┛'
            | '├'
            | '┣'
            | '┤'
            | '┫'
            | '┬'
            | '┳'
            | '┴'
            | '┻'
            | '┼'
            | '╋'
    )
}

#[inline]
fn compute_breathe_opacity(phase: f32) -> f32 {
    // Mirrors `@keyframes spectre-beam-breathe`: 0..0.45 solid 1.0, 0.45..0.72 fade to 0.16, 0.72..1.0 rise to 1.0
    if phase <= 0.45 {
        1.0
    } else if phase <= 0.72 {
        let t = (phase - 0.45) / 0.27;
        let ease = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
        1.0 - ease * (1.0 - 0.16)
    } else {
        let t = (phase - 0.72) / 0.28;
        let ease = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
        0.16 + ease * (1.0 - 0.16)
    }
}

fn resolve_color(
    color: Color,
    overrides: &alacritty_terminal::term::color::Colors,
    flags: Flags,
    is_fg: bool,
    alpha_scale: f32,
) -> D2D1_COLOR_F {
    let (mut r, mut g, mut b) = match color {
        Color::Spec(rgb) => (rgb.r, rgb.g, rgb.b),
        Color::Indexed(idx) => {
            if let Some(rgb) = overrides[idx as usize] {
                (rgb.r, rgb.g, rgb.b)
            } else {
                xterm_256_rgb(idx)
            }
        }
        Color::Named(named) => {
            // Bold-as-bright for ANSI 0..7 foreground (matches xterm.js `drawBoldTextInBrightColors: true`)
            let effective = if is_fg && flags.contains(Flags::BOLD) {
                match named {
                    NamedColor::Black => NamedColor::BrightBlack,
                    NamedColor::Red => NamedColor::BrightRed,
                    NamedColor::Green => NamedColor::BrightGreen,
                    NamedColor::Yellow => NamedColor::BrightYellow,
                    NamedColor::Blue => NamedColor::BrightBlue,
                    NamedColor::Magenta => NamedColor::BrightMagenta,
                    NamedColor::Cyan => NamedColor::BrightCyan,
                    NamedColor::White => NamedColor::BrightWhite,
                    other => other,
                }
            } else {
                named
            };
            if let Some(rgb) = overrides[effective] {
                (rgb.r, rgb.g, rgb.b)
            } else {
                named_rgb(effective)
            }
        }
    };

    if is_fg && flags.contains(Flags::DIM) {
        r = ((r as f32) * 0.65) as u8;
        g = ((g as f32) * 0.65) as u8;
        b = ((b as f32) * 0.65) as u8;
    }

    rgba(r, g, b, alpha_scale)
}

#[inline]
fn named_rgb(n: NamedColor) -> (u8, u8, u8) {
    match n {
        NamedColor::Black => ANSI_16[0],
        NamedColor::Red => ANSI_16[1],
        NamedColor::Green => ANSI_16[2],
        NamedColor::Yellow => ANSI_16[3],
        NamedColor::Blue => ANSI_16[4],
        NamedColor::Magenta => ANSI_16[5],
        NamedColor::Cyan => ANSI_16[6],
        NamedColor::White => ANSI_16[7],
        NamedColor::BrightBlack => ANSI_16[8],
        NamedColor::BrightRed => ANSI_16[9],
        NamedColor::BrightGreen => ANSI_16[10],
        NamedColor::BrightYellow => ANSI_16[11],
        NamedColor::BrightBlue => ANSI_16[12],
        NamedColor::BrightMagenta => ANSI_16[13],
        NamedColor::BrightCyan => ANSI_16[14],
        NamedColor::BrightWhite => ANSI_16[15],
        NamedColor::Foreground | NamedColor::BrightForeground => FG_DEFAULT,
        NamedColor::DimForeground => (0x8c, 0x94, 0xa2),
        NamedColor::Background => (0x12, 0x14, 0x18),
        NamedColor::Cursor => (0x9a, 0xc5, 0xee),
        NamedColor::DimBlack => dim_rgb(ANSI_16[0]),
        NamedColor::DimRed => dim_rgb(ANSI_16[1]),
        NamedColor::DimGreen => dim_rgb(ANSI_16[2]),
        NamedColor::DimYellow => dim_rgb(ANSI_16[3]),
        NamedColor::DimBlue => dim_rgb(ANSI_16[4]),
        NamedColor::DimMagenta => dim_rgb(ANSI_16[5]),
        NamedColor::DimCyan => dim_rgb(ANSI_16[6]),
        NamedColor::DimWhite => dim_rgb(ANSI_16[7]),
    }
}

#[inline]
fn dim_rgb((r, g, b): (u8, u8, u8)) -> (u8, u8, u8) {
    (
        (r as f32 * 0.66) as u8,
        (g as f32 * 0.66) as u8,
        (b as f32 * 0.66) as u8,
    )
}

#[inline]
fn xterm_256_rgb(idx: u8) -> (u8, u8, u8) {
    if idx < 16 {
        ANSI_16[idx as usize]
    } else if idx < 232 {
        let i = idx - 16;
        let r = i / 36;
        let g = (i % 36) / 6;
        let b = i % 6;
        let map = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        (map(r), map(g), map(b))
    } else {
        let v = 8 + (idx - 232) * 10;
        (v, v, v)
    }
}

unsafe fn bind_swapchain_target(
    dc: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
    dpi: f32,
) -> Result<(), String> {
    let surface: IDXGISurface = swap_chain
        .GetBuffer(0)
        .map_err(|e| format!("SwapChain GetBuffer(0) failed: {e}"))?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    let bitmap = dc
        .CreateBitmapFromDxgiSurface(&surface, Some(&props))
        .map_err(|e| format!("CreateBitmapFromDxgiSurface failed: {e}"))?;
    dc.SetTarget(&bitmap);
    Ok(())
}

unsafe fn load_embedded_fonts(
    dwrite: &IDWriteFactory5,
) -> Result<(IDWriteInMemoryFontFileLoader, IDWriteFontCollection1, IDWriteFontFallback), String> {
    let loader = dwrite
        .CreateInMemoryFontFileLoader()
        .map_err(|e| format!("CreateInMemoryFontFileLoader failed: {e}"))?;
    dwrite
        .RegisterFontFileLoader(&loader)
        .map_err(|e| format!("RegisterFontFileLoader failed: {e}"))?;

    let builder = dwrite
        .CreateFontSetBuilder()
        .map_err(|e| format!("CreateFontSetBuilder failed: {e}"))?;

    for font_bytes in [FIRA_CODE_TTF, INTER_TTF, NOTO_SYM2_TTF] {
        let ff = loader
            .CreateInMemoryFontFileReference(
                dwrite,
                font_bytes.as_ptr() as *const _,
                font_bytes.len() as u32,
                None,
            )
            .map_err(|e| format!("CreateInMemoryFontFileReference failed: {e}"))?;
        builder
            .AddFontFile(&ff)
            .map_err(|e| format!("AddFontFile failed: {e}"))?;
    }

    let font_set = builder
        .CreateFontSet()
        .map_err(|e| format!("CreateFontSet failed: {e}"))?;
    let collection1 = dwrite
        .CreateFontCollectionFromFontSet(&font_set)
        .map_err(|e| format!("CreateFontCollectionFromFontSet failed: {e}"))?;

    // Build offline fallback chain: Fira Code -> Noto Sans Symbols 2 -> Windows system fallback
    let fb_builder = dwrite
        .CreateFontFallbackBuilder()
        .map_err(|e| format!("CreateFontFallbackBuilder failed: {e}"))?;
    let range = [DWRITE_UNICODE_RANGE {
        first: 0x0000,
        last: 0x10_FFFF,
    }];
    let fam_fira = wide_null("Fira Code");
    let fam_noto = wide_null("Noto Sans Symbols 2");
    let targets = [fam_fira.as_ptr(), fam_noto.as_ptr()];
    let locale = wide_null("en-US");
    let col_base: IDWriteFontCollection = collection1.cast().map_err(|e| e.to_string())?;
    let _ = fb_builder.AddMapping(
        &range,
        &targets,
        &col_base,
        PCWSTR(locale.as_ptr()),
        PCWSTR::null(),
        1.0,
    );
    if let Ok(sys_fb) = dwrite.GetSystemFontFallback() {
        let _ = fb_builder.AddMappings(&sys_fb);
    }
    let fallback = fb_builder
        .CreateFontFallback()
        .map_err(|e| format!("CreateFontFallback failed: {e}"))?;

    Ok((loader, collection1, fallback))
}

unsafe fn create_term_formats(
    dwrite: &IDWriteFactory5,
    collection: &IDWriteFontCollection1,
    fallback: &IDWriteFontFallback,
    font_size: f32,
) -> Result<TermFormats, String> {
    let col_base: IDWriteFontCollection = collection.cast().map_err(|e| e.to_string())?;
    let make_fmt = |weight: DWRITE_FONT_WEIGHT, style: DWRITE_FONT_STYLE| -> Result<IDWriteTextFormat, String> {
        let fam = wide_null("Fira Code");
        let loc = wide_null("en-US");
        let fmt = dwrite
            .CreateTextFormat(
                PCWSTR(fam.as_ptr()),
                &col_base,
                weight,
                style,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                PCWSTR(loc.as_ptr()),
            )
            .map_err(|e| format!("CreateTextFormat(Fira Code) failed: {e}"))?;
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        if let Ok(fmt1) = fmt.cast::<IDWriteTextFormat1>() {
            let _ = fmt1.SetFontFallback(fallback);
        }
        Ok(fmt)
    };

    // Match SpecTerm's crisp weights: 400 Regular, 600 SemiBold (vibrant ls folders/paths)
    let regular = make_fmt(DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_STYLE_NORMAL)?;
    let bold = make_fmt(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_NORMAL)?;
    let italic = make_fmt(DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_STYLE_ITALIC)?;
    let bold_italic = make_fmt(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_ITALIC)?;

    // Dedicated Noto Sans Symbols 2 format for exact `◤◀⟨Ⓢ⟩` header parity
    let noto_fam = wide_null("Noto Sans Symbols 2");
    let loc = wide_null("en-US");
    let noto_sym = dwrite
        .CreateTextFormat(
            PCWSTR(noto_fam.as_ptr()),
            &col_base,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            PCWSTR(loc.as_ptr()),
        )
        .map_err(|e| format!("CreateTextFormat(Noto Sans Symbols 2) failed: {e}"))?;
    let _ = noto_sym.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    if let Ok(fmt1) = noto_sym.cast::<IDWriteTextFormat1>() {
        let _ = fmt1.SetFontFallback(fallback);
    }

    // Measure exact monospace cell advance & line height (`lineHeight: 1.2` like xterm.js)
    let sample: Vec<u16> = "MMMMMMMMMM".encode_utf16().collect();
    let layout = dwrite
        .CreateTextLayout(&sample, &regular, 1000.0, 200.0)
        .map_err(|e| format!("CreateTextLayout(metrics) failed: {e}"))?;
    let mut tm = DWRITE_TEXT_METRICS::default();
    let _ = layout.GetMetrics(&mut tm);

    let cell_w = if tm.width > 10.0 {
        tm.width / 10.0
    } else {
        font_size * 0.602
    };
    let cell_h = if tm.height > 4.0 {
        (tm.height * 1.12).round().max(font_size * 1.2)
    } else {
        (font_size * 1.42).round()
    };

    // Build pre-resolved ASCII glyph caches for ultra-fast Direct2D DrawGlyphRun!
    let build_face = |weight: DWRITE_FONT_WEIGHT, style: DWRITE_FONT_STYLE| -> Option<(GlyphFaceCache, f32)> {
        let fam_w = wide_null("Fira Code");
        let mut idx = 0u32;
        let mut exists = windows::core::BOOL(0);
        col_base.FindFamilyName(PCWSTR(fam_w.as_ptr()), &mut idx, &mut exists).ok()?;
        if !exists.as_bool() {
            return None;
        }
        let family = col_base.GetFontFamily(idx).ok()?;
        let font = family
            .GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, style)
            .ok()?;
        let face = font.CreateFontFace().ok()?;
        let mut fm = DWRITE_FONT_METRICS::default();
        face.GetMetrics(&mut fm);
        let ascent_dip = if fm.designUnitsPerEm > 0 {
            (fm.ascent as f32 / fm.designUnitsPerEm as f32) * font_size
        } else {
            font_size * 0.82
        };

        let mut codepoints = [0u32; 95];
        for (i, cp) in codepoints.iter_mut().enumerate() {
            *cp = 0x20 + i as u32;
        }
        let mut glyphs = [0u16; 95];
        face.GetGlyphIndices(codepoints.as_ptr(), 95, glyphs.as_mut_ptr())
            .ok()?;
        Some((
            GlyphFaceCache {
                face,
                ascii_glyphs: glyphs,
            },
            ascent_dip,
        ))
    };

    let (face_regular, baseline) = match build_face(DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_STYLE_NORMAL) {
        Some((cache, asc)) => (Some(cache), asc.round().max(font_size * 0.8)),
        None => (None, (font_size * 0.86).round()),
    };
    let face_bold = build_face(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_NORMAL).map(|(c, _)| c);
    let face_italic = build_face(DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_STYLE_ITALIC).map(|(c, _)| c);
    let face_bold_italic = build_face(DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_ITALIC).map(|(c, _)| c);

    Ok(TermFormats {
        regular,
        bold,
        italic,
        bold_italic,
        noto_sym,
        face_regular,
        face_bold,
        face_italic,
        face_bold_italic,
        metrics: CellMetrics {
            cell_w,
            cell_h,
            baseline,
            font_size,
        },
    })
}

unsafe fn create_ui_format(
    dwrite: &IDWriteFactory5,
    collection: &IDWriteFontCollection1,
    family: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    ellipsis: bool,
) -> Result<IDWriteTextFormat, String> {
    let col_base: IDWriteFontCollection = collection.cast().map_err(|e| e.to_string())?;
    let fam = wide_null(family);
    let loc = wide_null("en-US");
    let fmt = dwrite
        .CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            &col_base,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(loc.as_ptr()),
        )
        .map_err(|e| format!("CreateTextFormat({family}) failed: {e}"))?;
    let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    let _ = fmt.SetTextAlignment(align);
    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
    if ellipsis {
        if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            let _ = fmt.SetTrimming(&trim, &sign);
        }
    }
    Ok(fmt)
}
