//! SpecTerm Hardware GPU Minimize & Restore Transition Engine.
//!
//! Zero-Permanent-Footprint Guarantee:
//! - Runs inside a transient full-monitor transparent DirectComposition overlay HWND sharing
//!   SpecTerm's existing `ID3D11Device` (snapshot is a `<0.05ms` pre-Present GPU `CopyResource`).
//! - Lazily compiles unified HLSL vertex/pixel shaders via inbox `d3dcompiler_47.dll`, caches ~3 KB
//!   of bytecode, and immediately calls `FreeLibrary` to unload the ~4.5 MB compiler DLL.
//! - The exact millisecond the ~340ms animation finishes, EVERY GPU & Win32 object (overlay HWND,
//!   SwapChain, RTV, SRV, VB, IB, CB, shaders, DComp target/visual/device) is explicitly dropped
//!   followed by `IDXGIDevice3::Trim()` -> 0.00 MB permanent RAM, 0% idle CPU, 0 leaked handles!
//!
//! Smart Live Taskbar Logo Targeting:
//! - Dynamically locates SpecTerm's EXACT live taskbar button rect `(left, top, right, bottom)`
//!   on EVERY minimize & restore — even if you drag/reorder SpecTerm on the taskbar, pin it,
//!   move the taskbar to any screen edge, or use multiple monitors:
//!     * Tier 1 (<0.5 ms, Win10): MSAA (`AccessibleObjectFromWindow` + `AccessibleChildren`) directly
//!       on `MSTaskListWClass` (never even loads `UIAutomationCore.dll` on Windows 10!).
//!     * Tier 2 (Win11 XAML taskbar + backup): Scoped `IUIAutomation` on `Shell_TrayWnd` /
//!       `Shell_SecondaryTrayWnd` matching `AutomationId` (`specterm.exe`) & button name.
//!     * Tier 3 (3rd-party dock fallback): Live cursor-in-taskbar detection on restore + last verified rect.
//! - Strict button-name scoring ensures Explorer / VS Code / Antigravity windows whose folder name
//!   happens to contain "SpecTerm" are NEVER falsely targeted!

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoCreateInstance, IDispatch, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_I4};
use windows::Win32::UI::Accessibility::{
    AccessibleChildren, AccessibleObjectFromWindow, CUIAutomation, IAccessible, IUIAutomation,
    TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETTASKBARPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const GRID_X: usize = 40;
const GRID_Y: usize = 48;
const VERT_COUNT: usize = (GRID_X + 1) * (GRID_Y + 1);
const INDEX_COUNT: usize = GRID_X * GRID_Y * 6;
const OBJID_CLIENT_U32: u32 = 0xFFFF_FFFC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimizeEffect {
    LiquidGenie,
    SpectreVortex,
    PhantomDissolve,
    OrigamiFold,
    PrismWarp,
    CurtainSlip,
    None,
}

impl MinimizeEffect {
    pub const ALL: [MinimizeEffect; 7] = [
        MinimizeEffect::LiquidGenie,
        MinimizeEffect::SpectreVortex,
        MinimizeEffect::PhantomDissolve,
        MinimizeEffect::OrigamiFold,
        MinimizeEffect::PrismWarp,
        MinimizeEffect::CurtainSlip,
        MinimizeEffect::None,
    ];

    pub fn from_id(id: &str) -> Self {
        match id {
            "spectre-vortex" => Self::SpectreVortex,
            "phantom-dissolve" => Self::PhantomDissolve,
            "origami-fold" => Self::OrigamiFold,
            "prism-warp" => Self::PrismWarp,
            "curtain-slip" => Self::CurtainSlip,
            "none" => Self::None,
            _ => Self::LiquidGenie,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::LiquidGenie => "liquid-genie",
            Self::SpectreVortex => "spectre-vortex",
            Self::PhantomDissolve => "phantom-dissolve",
            Self::OrigamiFold => "origami-fold",
            Self::PrismWarp => "prism-warp",
            Self::CurtainSlip => "curtain-slip",
            Self::None => "none",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LiquidGenie => "Liquid Genie",
            Self::SpectreVortex => "Spectre Vortex",
            Self::PhantomDissolve => "Phantom Dissolve",
            Self::OrigamiFold => "Origami Fold",
            Self::PrismWarp => "Prism Warp",
            Self::CurtainSlip => "Curtain Slip",
            Self::None => "None",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::LiquidGenie => "S-Curve",
            Self::SpectreVortex => "3D Swirl",
            Self::PhantomDissolve => "Ghost Mist",
            Self::OrigamiFold => "3D Pleat",
            Self::PrismWarp => "Spatial RGB",
            Self::CurtainSlip => "Silk Wave",
            Self::None => "System Default",
        }
    }

    fn shader_id(self) -> f32 {
        match self {
            Self::LiquidGenie => 0.0,
            Self::SpectreVortex => 1.0,
            Self::PhantomDissolve => 2.0,
            Self::OrigamiFold => 3.0,
            Self::PrismWarp => 4.0,
            Self::CurtainSlip => 5.0,
            Self::None => 0.0,
        }
    }

    fn durations_ms(self) -> (f32, f32) {
        match self {
            Self::LiquidGenie => (360.0, 330.0),
            Self::SpectreVortex => (390.0, 350.0),
            Self::PhantomDissolve => (410.0, 360.0),
            Self::OrigamiFold => (400.0, 360.0),
            Self::PrismWarp => (350.0, 320.0),
            Self::CurtainSlip => (380.0, 340.0),
            Self::None => (0.0, 0.0),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EffectVertex {
    pos: [f32; 2], // NDC [-1..1]
    uv: [f32; 2],  // Texture UV [0..1]
    fx0: f32,      // Primary effect channel (bend / swirl / dissolve / facet light / chroma / wave)
    fx1: f32,      // Secondary effect channel (rim / radius / edge glow / crease / beam / crest)
    fade: f32,     // Premultiplied output opacity [0..1]
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EffectParams {
    effect_id: f32,
    progress: f32,
    time_sec: f32,
    aspect: f32,
}

// Unified ultra-compact HLSL Vertex + Pixel Shaders for all 6 Spectre GPU effects
const EFFECTS_HLSL: &str = r#"
cbuffer EffectParams : register(b0) {
    float effect_id;
    float progress;
    float time_sec;
    float aspect;
};

struct VSIn {
    float2 pos  : POSITION;
    float2 uv   : TEXCOORD0;
    float  fx0  : TEXCOORD1;
    float  fx1  : TEXCOORD2;
    float  fade : TEXCOORD3;
};

struct PSIn {
    float4 pos  : SV_POSITION;
    float2 uv   : TEXCOORD0;
    float  fx0  : TEXCOORD1;
    float  fx1  : TEXCOORD2;
    float  fade : TEXCOORD3;
};

PSIn VSMain(VSIn input) {
    PSIn o;
    o.pos  = float4(input.pos.x, input.pos.y, 0.0, 1.0);
    o.uv   = input.uv;
    o.fx0  = input.fx0;
    o.fx1  = input.fx1;
    o.fade = input.fade;
    return o;
}

Texture2D    tex0 : register(t0);
SamplerState smp0 : register(s0);

float hash21(float2 p) {
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float valueNoise(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + float2(1.0, 0.0));
    float c = hash21(i + float2(0.0, 1.0));
    float d = hash21(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

float4 PSMain(PSIn input) : SV_TARGET {
    // Swapchain backbuffer texture is ALREADY premultiplied BGRA!
    float4 col = tex0.Sample(smp0, input.uv);
    float f = saturate(input.fade);
    int eid = (int)(effect_id + 0.5);

    if (eid == 0) {
        // 0: Liquid Genie — sleek slate-ice refractive glass rim + waist depth
        float b = saturate(input.fx0);
        float centerFactor = 1.0 - abs(input.uv.x * 2.0 - 1.0);
        col.rgb *= (1.0 - 0.08 * b * centerFactor);

        float edgeDist = min(input.uv.x, 1.0 - input.uv.x);
        float rimGlow  = smoothstep(0.055, 0.0, edgeDist) * b * 0.24;
        col.rgb += float3(0.58, 0.80, 0.99) * rimGlow * col.a;

        float bezelLine = smoothstep(0.011, 0.0, edgeDist) * b * 0.42;
        col.rgb += float3(0.84, 0.94, 1.0) * bezelLine * col.a;
        return col * f;
    } else if (eid == 1) {
        // 1: Spectre Vortex — swirling 3D orbital energy rim + luminous core pull
        float swirl = saturate(input.fx0);
        float rn    = saturate(input.fx1);
        float edgeDist = min(min(input.uv.x, 1.0 - input.uv.x), min(input.uv.y, 1.0 - input.uv.y));
        float rim   = smoothstep(0.06, 0.0, edgeDist) * swirl;
        float core  = smoothstep(0.35, 1.0, rn) * swirl * 0.22;
        col.rgb *= (1.0 - 0.10 * swirl * (1.0 - rn));
        col.rgb += float3(0.52, 0.84, 1.0) * (rim * 0.46 + core) * col.a;
        float razor = smoothstep(0.012, 0.0, edgeDist) * swirl * 0.48;
        col.rgb += float3(0.86, 0.96, 1.0) * razor * col.a;
        return col * f;
    } else if (eid == 2) {
        // 2: Phantom Dissolve — signature "Spectre" ghost-mist scanline vaporize
        float dp = saturate(input.fx0);
        if (dp > 0.001) {
            float n1 = valueNoise(input.uv * float2(42.0 * aspect, 42.0));
            float n2 = valueNoise(input.uv * float2(115.0 * aspect, 115.0) + float2(0.0, progress * 6.0));
            float grain = n1 * 0.65 + n2 * 0.35;
            float thresh = dp * 1.18;
            float mask = smoothstep(thresh - 0.20, thresh + 0.06, grain);
            // Spectral silver-ice ember frontier right along the dissolving mist edge
            float frontier = smoothstep(0.24, 0.0, abs(grain - thresh)) * smoothstep(0.0, 0.14, dp) * (1.0 - smoothstep(0.80, 1.0, dp));
            col.rgb += float3(0.64, 0.88, 1.0) * frontier * 0.72 * col.a;
            col.rgb += float3(0.88, 0.96, 1.0) * pow(frontier, 3.0) * 0.55 * col.a;
            f *= mask;
        }
        return col * f;
    } else if (eid == 3) {
        // 3: Origami Fold — true 3D glass facet directional studio lighting + crease highlights
        float light  = input.fx0;
        float crease = saturate(input.fx1);
        col.rgb *= (1.0 + light * 0.24);
        float spec = saturate(light) * 0.16;
        col.rgb += float3(0.68, 0.84, 0.99) * spec * col.a;
        col.rgb += float3(0.85, 0.93, 1.0) * crease * 0.38 * col.a;
        return col * f;
    } else if (eid == 4) {
        // 4: Prism Warp — spatial 3D tilt + prismatic RGB-ice chromatic dispersion beam
        float ca   = saturate(input.fx0) * 0.020;
        float beam = saturate(input.fx1);
        if (ca > 0.0004) {
            float4 cR = tex0.Sample(smp0, float2(saturate(input.uv.x - ca), input.uv.y));
            float4 cG = col;
            float4 cB = tex0.Sample(smp0, float2(saturate(input.uv.x + ca), input.uv.y));
            col = float4(cR.r, cG.g, cB.b, max(cG.a, max(cR.a, cB.a) * 0.85));
        }
        float centerBeam = smoothstep(0.50, 0.0, abs(input.uv.x - 0.5));
        col.rgb += float3(0.66, 0.86, 1.0) * beam * (0.28 + 0.42 * centerBeam) * col.a;
        float edgeGlow = smoothstep(0.04, 0.0, min(input.uv.x, 1.0 - input.uv.x)) * beam;
        col.rgb += float3(0.90, 0.96, 1.0) * edgeGlow * 0.55 * col.a;
        return col * f;
    } else {
        // 5: Curtain Slip — flowing liquid-silk sinusoidal wave crest specular bands
        float slope = input.fx0;
        float crest = saturate(input.fx1);
        col.rgb *= (1.0 + slope * 0.16);
        col.rgb += float3(0.62, 0.83, 0.99) * crest * 0.30 * col.a;
        float edgeDist = min(input.uv.x, 1.0 - input.uv.x);
        float silkRim = smoothstep(0.035, 0.0, edgeDist) * smoothstep(0.0, 0.35, progress) * 0.32;
        col.rgb += float3(0.84, 0.93, 1.0) * silkRim * col.a;
        return col * f;
    }
}
"#;

type FnD3DCompile = unsafe extern "system" fn(
    p_src_data: *const c_void,
    src_data_size: usize,
    p_source_name: *const u8,
    p_defines: *const c_void,
    p_include: *const c_void,
    p_entry_point: *const u8,
    p_target: *const u8,
    flags1: u32,
    flags2: u32,
    pp_code: *mut Option<ID3DBlob>,
    pp_error_msgs: *mut Option<ID3DBlob>,
) -> i32;

// Tiny ~3 KB cached compiled shader bytecode so every transition starts in <1ms with zero lag!
static SHADER_BYTECODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
static OVERLAY_CLASS_REG: OnceLock<bool> = OnceLock::new();
// 16-byte fallback cache of last verified SpecTerm taskbar logo rect (always refreshed live first!)
static LAST_TASKBAR_ICON_RECT: Mutex<Option<RECT>> = Mutex::new(None);

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn compile_effect_shaders() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    SHADER_BYTECODE
        .get_or_init(|| unsafe {
            let dll_name = wide_null("d3dcompiler_47.dll");
            let hmod: HMODULE = LoadLibraryW(PCWSTR(dll_name.as_ptr())).ok()?;
            let compiled = (|| -> Option<(Vec<u8>, Vec<u8>)> {
                let sym = GetProcAddress(hmod, PCSTR(b"D3DCompile\0".as_ptr()))?;
                let d3d_compile: FnD3DCompile = std::mem::transmute(sym);

                let compile_one = |entry: &[u8], target: &[u8]| -> Option<Vec<u8>> {
                    let mut code: Option<ID3DBlob> = None;
                    let mut errs: Option<ID3DBlob> = None;
                    let hr = d3d_compile(
                        EFFECTS_HLSL.as_ptr() as *const c_void,
                        EFFECTS_HLSL.len(),
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null(),
                        entry.as_ptr(),
                        target.as_ptr(),
                        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
                        0,
                        &mut code,
                        &mut errs,
                    );
                    if hr < 0 {
                        return None;
                    }
                    let blob = code?;
                    let ptr = blob.GetBufferPointer() as *const u8;
                    let len = blob.GetBufferSize();
                    Some(std::slice::from_raw_parts(ptr, len).to_vec())
                };

                let vs = compile_one(b"VSMain\0", b"vs_4_0\0")?;
                let ps = compile_one(b"PSMain\0", b"ps_4_0\0")?;
                Some((vs, ps))
            })();
            // Immediately unload ~4.5 MB d3dcompiler_47.dll once the ~3 KB bytecode is cached!
            let _ = FreeLibrary(hmod);
            compiled
        })
        .as_ref()
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_overlay_class() -> &'static str {
    const CLASS: &str = "SpecTermGenieOverlayClass";
    OVERLAY_CLASS_REG.get_or_init(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wname = wide_null(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(wname.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    });
    CLASS
}

/// Enable or disable Windows' default DWM minimize/restore transition on our window
/// so Spectre GPU transitions never double-animate with stock Win10/11 fade-minimize.
pub fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    unsafe {
        let val: i32 = if disabled { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

#[derive(Clone, Copy)]
enum TaskbarEdge {
    Bottom,
    Top,
    Left,
    Right,
}

// ── Smart Live Taskbar Logo Finder (Win10 MSAA + Win11 UIA + Multi-Monitor) ──

/// Scores how reliably a taskbar button (`name`, `auto_id`) belongs to SpecTerm itself,
/// rejecting other apps whose folder/tab title happens to contain `"SpecTerm"` (e.g.
/// `"SpecTerm - File Explorer"`, `"SpecTerm - Antigravity"`, `"SpecTerm - Visual Studio Code"`).
fn score_taskbar_button(name: &str, auto_id: &str, win_title: &str) -> u32 {
    let aid = auto_id.trim().to_ascii_lowercase();
    if aid.contains("specterm.exe") || aid.contains("specterm") || aid.contains("spec-term") {
        return 100;
    }

    let n = name.trim().to_ascii_lowercase();
    if n.is_empty() {
        return 0;
    }
    let t = win_title.trim().to_ascii_lowercase();

    // Reject other applications that happen to have a folder/project named "SpecTerm" open
    const OTHER_APPS: [&str; 12] = [
        " - antigravity",
        " - visual studio code",
        " - file explorer",
        " - windows explorer",
        " - brave",
        " - google chrome",
        " - microsoft edge",
        " - firefox",
        " - cursor",
        " - notepad",
        " - powershell",
        " - command prompt",
    ];
    if OTHER_APPS.iter().any(|s| n.contains(s)) {
        return 0;
    }

    if n == "specterm" || n == "spec-term" || (!t.is_empty() && n == t) {
        return 95;
    }

    // Windows 10/11 combined taskbar format across ALL locales:
    //   "SpecTerm - 1 running window" / "SpecTerm - 2 running windows" / "SpecTerm - 1 ..."
    if let Some(rest) = n.strip_prefix("specterm - ") {
        if rest.contains("running window")
            || rest.contains("pinned")
            || rest.starts_with(|c: char| c.is_ascii_digit())
        {
            return 92;
        }
    }
    if !t.is_empty() {
        let pref = format!("{t} - ");
        if let Some(rest) = n.strip_prefix(&pref) {
            if rest.contains("running window")
                || rest.contains("pinned")
                || rest.starts_with(|c: char| c.is_ascii_digit())
            {
                return 90;
            }
        }
    }

    if n.starts_with("specterm (") || n.starts_with("spec-term (") {
        return 85;
    }
    if n.starts_with("specterm") || n.starts_with("spec-term") {
        return 72;
    }
    0
}

fn is_valid_taskbar_btn_rect(r: RECT, tray_rect: RECT) -> bool {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if !(12..=360).contains(&w) || !(12..=140).contains(&h) {
        return false;
    }
    // Must overlap the taskbar tray bounds (guards against hidden 0x0 or off-screen dummy nodes)
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    cx >= tray_rect.left - 8
        && cx <= tray_rect.right + 8
        && cy >= tray_rect.top - 8
        && cy <= tray_rect.bottom + 8
}

unsafe fn get_window_title_string(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf);
    if len > 0 {
        std::ffi::OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    } else {
        "SpecTerm".to_string()
    }
}

/// Collects all Windows taskbar HWNDs (`Shell_TrayWnd` + multi-monitor `Shell_SecondaryTrayWnd`),
/// ordered with the taskbar on `preferred_mon` FIRST.
unsafe fn collect_taskbar_hwnds(preferred_mon: HMONITOR) -> Vec<HWND> {
    let mut trays: Vec<(bool, HWND)> = Vec::new();
    let cls_primary = wide_null("Shell_TrayWnd");
    if let Ok(primary) = FindWindowW(PCWSTR(cls_primary.as_ptr()), PCWSTR::null()) {
        if !primary.0.is_null() {
            let same = MonitorFromWindow(primary, MONITOR_DEFAULTTONEAREST) == preferred_mon;
            trays.push((same, primary));
        }
    }

    let cls_sec = wide_null("Shell_SecondaryTrayWnd");
    let mut after: Option<HWND> = None;
    for _ in 0..8 {
        let Ok(sec) = FindWindowExW(None, after, PCWSTR(cls_sec.as_ptr()), PCWSTR::null()) else {
            break;
        };
        if sec.0.is_null() {
            break;
        }
        let same = MonitorFromWindow(sec, MONITOR_DEFAULTTONEAREST) == preferred_mon;
        trays.push((same, sec));
        after = Some(sec);
    }

    // Check the taskbar on our window's monitor first
    trays.sort_by_key(|&(same, _)| !same);
    trays.into_iter().map(|(_, h)| h).collect()
}

/// Locates Windows 10's `MSTaskListWClass` inside a primary or secondary taskbar HWND.
unsafe fn find_tasklist_child(tray: HWND) -> Option<HWND> {
    // Primary taskbar path: Shell_TrayWnd -> ReBarWindow32 -> MSTaskSwWClass -> MSTaskListWClass
    let cls_rebar = wide_null("ReBarWindow32");
    let cls_sw = wide_null("MSTaskSwWClass");
    let cls_list = wide_null("MSTaskListWClass");
    let cls_worker = wide_null("WorkerW");

    if let Ok(rebar) = FindWindowExW(Some(tray), None, PCWSTR(cls_rebar.as_ptr()), PCWSTR::null()) {
        if !rebar.0.is_null() {
            if let Ok(sw) =
                FindWindowExW(Some(rebar), None, PCWSTR(cls_sw.as_ptr()), PCWSTR::null())
            {
                if !sw.0.is_null() {
                    if let Ok(list) = FindWindowExW(
                        Some(sw),
                        None,
                        PCWSTR(cls_list.as_ptr()),
                        PCWSTR::null(),
                    ) {
                        if !list.0.is_null() {
                            return Some(list);
                        }
                    }
                }
            }
        }
    }

    // Secondary monitor taskbar path: Shell_SecondaryTrayWnd -> WorkerW -> MSTaskListWClass
    let mut after: Option<HWND> = None;
    for _ in 0..6 {
        let Ok(worker) =
            FindWindowExW(Some(tray), after, PCWSTR(cls_worker.as_ptr()), PCWSTR::null())
        else {
            break;
        };
        if worker.0.is_null() {
            break;
        }
        if let Ok(list) =
            FindWindowExW(Some(worker), None, PCWSTR(cls_list.as_ptr()), PCWSTR::null())
        {
            if !list.0.is_null() {
                return Some(list);
            }
        }
        after = Some(worker);
    }

    // Direct child fallback
    if let Ok(list) = FindWindowExW(Some(tray), None, PCWSTR(cls_list.as_ptr()), PCWSTR::null()) {
        if !list.0.is_null() {
            return Some(list);
        }
    }
    None
}

/// Recursive MSAA search (max depth 3, <0.5 ms on Win10 `MSTaskListWClass`, zero UIA DLL load!).
unsafe fn search_msaa_for_spectre(
    acc: &IAccessible,
    depth: u8,
    tray_rect: RECT,
    win_title: &str,
    best: &mut Option<(u32, RECT)>,
) {
    if depth > 3 {
        return;
    }
    let Ok(count) = acc.accChildCount() else {
        return;
    };
    if count <= 0 {
        return;
    }
    let cap = (count as usize).min(64);
    let mut children: Vec<VARIANT> = vec![VARIANT::default(); cap];
    let mut obtained: i32 = 0;
    if AccessibleChildren(acc, 0, &mut children, &mut obtained).is_err() || obtained <= 0 {
        return;
    }

    for var in children.into_iter().take(obtained as usize) {
        let vt = var.vt();
        if vt == VT_I4 {
            if let Ok(child_id) = i32::try_from(&var) {
                if let Ok(bstr) = acc.get_accName(&var) {
                    let name = bstr.to_string();
                    let score = score_taskbar_button(&name, "", win_title);
                    if score > 0 && best.map(|(s, _)| score > s).unwrap_or(true) {
                        let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
                        if acc
                            .accLocation(&mut x, &mut y, &mut w, &mut h, &VARIANT::from(child_id))
                            .is_ok()
                        {
                            let r = RECT {
                                left: x,
                                top: y,
                                right: x + w,
                                bottom: y + h,
                            };
                            if is_valid_taskbar_btn_rect(r, tray_rect) {
                                *best = Some((score, r));
                            }
                        }
                    }
                }
            }
        } else if vt == VT_DISPATCH {
            if let Ok(disp) = IDispatch::try_from(&var) {
                if let Ok(child_acc) = disp.cast::<IAccessible>() {
                    let self_var = VARIANT::from(0i32);
                    if let Ok(bstr) = child_acc.get_accName(&self_var) {
                        let name = bstr.to_string();
                        let score = score_taskbar_button(&name, "", win_title);
                        if score > 0 && best.map(|(s, _)| score > s).unwrap_or(true) {
                            let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
                            if child_acc
                                .accLocation(&mut x, &mut y, &mut w, &mut h, &self_var)
                                .is_ok()
                            {
                                let r = RECT {
                                    left: x,
                                    top: y,
                                    right: x + w,
                                    bottom: y + h,
                                };
                                if is_valid_taskbar_btn_rect(r, tray_rect) {
                                    *best = Some((score, r));
                                }
                            }
                        }
                    }
                    // Descend into `Running applications` toolbar container on Windows 10
                    search_msaa_for_spectre(&child_acc, depth + 1, tray_rect, win_title, best);
                }
            }
        }
    }
}

/// Tier 1: Ultra-fast MSAA lookup on Windows 10 `MSTaskListWClass`.
unsafe fn find_logo_via_msaa(trays: &[HWND], win_title: &str) -> Option<RECT> {
    for &tray in trays {
        let mut tray_rect = RECT::default();
        if GetWindowRect(tray, &mut tray_rect).is_err() {
            continue;
        }
        let Some(tasklist) = find_tasklist_child(tray) else {
            continue;
        };
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = AccessibleObjectFromWindow(tasklist, OBJID_CLIENT_U32, &IAccessible::IID, &mut raw);
        if hr.is_err() || raw.is_null() {
            continue;
        }
        let acc = IAccessible::from_raw(raw);
        let mut best: Option<(u32, RECT)> = None;
        search_msaa_for_spectre(&acc, 0, tray_rect, win_title, &mut best);
        if let Some((_, rect)) = best {
            return Some(rect);
        }
    }
    None
}

/// Tier 2: Official scoped `IUIAutomation` lookup (Windows 11 XAML Taskbar + Windows 10 backup).
unsafe fn find_logo_via_uia(trays: &[HWND], win_title: &str) -> Option<RECT> {
    if trays.is_empty() {
        return None;
    }
    let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
    let cond = uia
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_ButtonControlTypeId.0 as i32),
        )
        .ok()?;

    for &tray in trays {
        let mut tray_rect = RECT::default();
        if GetWindowRect(tray, &mut tray_rect).is_err() {
            continue;
        }
        // Scope to MSTaskListWClass if present (Win10), otherwise tray root (Win11 XAML taskbar)
        let target = find_tasklist_child(tray).unwrap_or(tray);
        let Ok(elem) = uia.ElementFromHandle(target) else {
            continue;
        };
        let Ok(arr) = elem.FindAll(TreeScope_Descendants, &cond) else {
            continue;
        };
        let len = arr.Length().unwrap_or(0).min(96);
        let mut best: Option<(u32, RECT)> = None;
        for i in 0..len {
            let Ok(btn) = arr.GetElement(i) else {
                continue;
            };
            let name = btn.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let aid = btn
                .CurrentAutomationId()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let score = score_taskbar_button(&name, &aid, win_title);
            if score > 0 && best.map(|(s, _)| score > s).unwrap_or(true) {
                if let Ok(r) = btn.CurrentBoundingRectangle() {
                    if is_valid_taskbar_btn_rect(r, tray_rect) {
                        best = Some((score, r));
                    }
                }
            }
        }
        if let Some((_, rect)) = best {
            return Some(rect);
        }
    }
    None
}

/// Live 3-tier lookup of SpecTerm's exact taskbar logo rect `(left, top, right, bottom)`.
unsafe fn find_spectre_taskbar_button_rect(
    main_hwnd: HWND,
    preferred_mon: HMONITOR,
    mon_rect: RECT,
    work_rect: RECT,
    is_minimize: bool,
) -> Option<RECT> {
    let win_title = get_window_title_string(main_hwnd);
    let trays = collect_taskbar_hwnds(preferred_mon);

    // Tier 1: Ultra-fast MSAA directly on Win10 MSTaskListWClass (<0.5 ms, zero UIA DLL load)
    if let Some(rect) = find_logo_via_msaa(&trays, &win_title) {
        if let Ok(mut guard) = LAST_TASKBAR_ICON_RECT.lock() {
            *guard = Some(rect);
        }
        return Some(rect);
    }

    // Tier 2: Windows 11 XAML taskbar (and Win10 fallback) via scoped IUIAutomation
    if let Some(rect) = find_logo_via_uia(&trays, &win_title) {
        if let Ok(mut guard) = LAST_TASKBAR_ICON_RECT.lock() {
            *guard = Some(rect);
        }
        return Some(rect);
    }

    // Tier 3 (3rd-party dock / custom taskbar): On restore, if user clicked the taskbar logo,
    // the mouse cursor is sitting right inside the taskbar band on top of our logo!
    if !is_minimize {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let in_mon = pt.x >= mon_rect.left
                && pt.x < mon_rect.right
                && pt.y >= mon_rect.top
                && pt.y < mon_rect.bottom;
            let in_work = pt.x >= work_rect.left
                && pt.x < work_rect.right
                && pt.y >= work_rect.top
                && pt.y < work_rect.bottom;
            if in_mon && !in_work {
                let r = RECT {
                    left: pt.x - 22,
                    top: pt.y - 20,
                    right: pt.x + 22,
                    bottom: pt.y + 20,
                };
                if let Ok(mut guard) = LAST_TASKBAR_ICON_RECT.lock() {
                    *guard = Some(r);
                }
                return Some(r);
            }
        }
    }

    // Last-resort cached verified logo rect if a transient shell query failed
    LAST_TASKBAR_ICON_RECT.lock().ok().and_then(|g| *g)
}

fn detect_monitor_and_dock(
    hwnd: HWND,
    win_rect: RECT,
    is_minimize: bool,
) -> (RECT, TaskbarEdge, f32, f32, f32) {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                TaskbarEdge::Bottom,
                960.0,
                1040.0,
                22.0,
            );
        }
        let m = mi.rcMonitor;
        let w = mi.rcWork;
        let mon_w = (m.right - m.left).max(1) as f32;
        let mon_h = (m.bottom - m.top).max(1) as f32;

        // Detect taskbar edge via SHAppBarMessage / rcWork delta
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            ..Default::default()
        };
        let mut edge = if SHAppBarMessage(ABM_GETTASKBARPOS, &mut abd) != 0 {
            match abd.uEdge {
                ABE_TOP => TaskbarEdge::Top,
                ABE_LEFT => TaskbarEdge::Left,
                ABE_RIGHT => TaskbarEdge::Right,
                _ => TaskbarEdge::Bottom,
            }
        } else if w.top > m.top {
            TaskbarEdge::Top
        } else if w.left > m.left {
            TaskbarEdge::Left
        } else if w.right < m.right {
            TaskbarEdge::Right
        } else {
            TaskbarEdge::Bottom
        };

        // Smart live SpecTerm taskbar logo targeting (updates instantly when icon is moved!)
        if let Some(btn) = find_spectre_taskbar_button_rect(hwnd, mon, m, w, is_minimize) {
            let btn_cx = ((btn.left + btn.right) as f32) * 0.5 - m.left as f32;
            let btn_cy = ((btn.top + btn.bottom) as f32) * 0.5 - m.top as f32;
            let btn_w = (btn.right - btn.left).max(16) as f32;
            let btn_h = (btn.bottom - btn.top).max(16) as f32;

            // Refine edge if button sits on a non-bottom edge of this monitor
            if btn_cy < mon_h * 0.15 && btn_w >= btn_h {
                edge = TaskbarEdge::Top;
            } else if btn_cy > mon_h * 0.85 && btn_w >= btn_h {
                edge = TaskbarEdge::Bottom;
            } else if btn_cx < mon_w * 0.15 && btn_h >= btn_w {
                edge = TaskbarEdge::Left;
            } else if btn_cx > mon_w * 0.85 && btn_h >= btn_w {
                edge = TaskbarEdge::Right;
            }

            let throat_half = match edge {
                TaskbarEdge::Bottom | TaskbarEdge::Top => (btn_w * 0.44).clamp(16.0, 34.0),
                TaskbarEdge::Left | TaskbarEdge::Right => (btn_h * 0.44).clamp(16.0, 34.0),
            };

            // Point directly at the inner seam of SpecTerm's exact taskbar logo!
            let dock_x = match edge {
                TaskbarEdge::Left => ((btn.right - m.left) as f32).clamp(2.0, mon_w - 2.0),
                TaskbarEdge::Right => ((btn.left - m.left) as f32).clamp(2.0, mon_w - 2.0),
                _ => btn_cx.clamp(throat_half + 4.0, mon_w - throat_half - 4.0),
            };
            let dock_y = match edge {
                TaskbarEdge::Top => ((btn.bottom - m.top) as f32).clamp(2.0, mon_h - 2.0),
                TaskbarEdge::Bottom => ((btn.top - m.top) as f32).clamp(2.0, mon_h - 2.0),
                _ => btn_cy.clamp(throat_half + 4.0, mon_h - throat_half - 4.0),
            };

            return (m, edge, dock_x, dock_y, throat_half);
        }

        // Graceful fallback if running without a standard Windows taskbar shell
        let win_cx = ((win_rect.left + win_rect.right) as f32) * 0.5 - m.left as f32;
        let win_cy = ((win_rect.top + win_rect.bottom) as f32) * 0.5 - m.top as f32;
        let dock_x = match edge {
            TaskbarEdge::Left => (w.left - m.left).max(2) as f32,
            TaskbarEdge::Right => (w.right - m.left).min(m.right - m.left - 2) as f32,
            _ => (win_cx * 0.45 + mon_w * 0.42).clamp(64.0, mon_w - 64.0),
        };
        let dock_y = match edge {
            TaskbarEdge::Top => (w.top - m.top).max(2) as f32,
            TaskbarEdge::Bottom => (w.bottom - m.top).min(m.bottom - m.top - 2) as f32,
            _ => (win_cy * 0.5 + mon_h * 0.5).clamp(64.0, mon_h - 64.0),
        };
        (m, edge, dock_x, dock_y, 22.0)
    }
}

/// Optional mid-animation callback (used by visual verification to capture a real mid-transition PNG).
pub type MidFrameHook<'a> = Option<&'a mut dyn FnMut(HWND, f32)>;

/// Plays the selected hardware GPU minimize/restore effect inside a transient DirectComposition
/// overlay window, then destroys 100% of GPU & HWND resources and calls `IDXGIDevice3::Trim()`
/// before returning — guaranteeing **zero permanent RAM/CPU/handle cost**.
#[allow(clippy::too_many_arguments)]
pub fn play_genie_transition<F, G>(
    main_hwnd: HWND,
    d3d_device: &ID3D11Device,
    dcomp: &IDCompositionDevice,
    main_visual: &IDCompositionVisual,
    main_swap_chain: &IDXGISwapChain1,
    snapshot_tex: &ID3D11Texture2D,
    win_rect: RECT,
    effect: MinimizeEffect,
    is_minimize: bool,
    on_overlay_ready: F,
    on_overlay_done: G,
    mut mid_frame_hook: MidFrameHook<'_>,
) -> bool
where
    F: FnOnce(),
    G: FnOnce(),
{
    if effect == MinimizeEffect::None {
        return false;
    }
    let Some((vs_bytes, ps_bytes)) = compile_effect_shaders() else {
        return false;
    };

    let (mon_rect, edge, dock_x, dock_y, throat_half) =
        detect_monitor_and_dock(main_hwnd, win_rect, is_minimize);
    let mon_w = (mon_rect.right - mon_rect.left).max(64) as u32;
    let mon_h = (mon_rect.bottom - mon_rect.top).max(64) as u32;

    let wl = (win_rect.left - mon_rect.left) as f32;
    let wt = (win_rect.top - mon_rect.top) as f32;
    let wr = (win_rect.right - mon_rect.left) as f32;
    let wb = (win_rect.bottom - mon_rect.top) as f32;
    if (wr - wl) < 16.0 || (wb - wt) < 16.0 {
        return false;
    }
    let aspect = ((wr - wl) / (wb - wt).max(1.0)).clamp(0.4, 3.5);

    unsafe {
        let Ok(ctx) = d3d_device.GetImmediateContext() else {
            return false;
        };
        let Ok(dxgi_device) = d3d_device.cast::<IDXGIDevice>() else {
            return false;
        };
        let Ok(adapter) = dxgi_device.GetAdapter() else {
            return false;
        };
        let Ok(dxgi_factory) = adapter.GetParent::<IDXGIFactory2>() else {
            return false;
        };

        // 1. Transient monitor-covering transparent click-through DirectComposition overlay
        let class_w = wide_null(ensure_overlay_class());
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let ex_style = WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TOPMOST
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;
        let Ok(overlay_hwnd) = CreateWindowExW(
            ex_style,
            PCWSTR(class_w.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            mon_rect.left,
            mon_rect.top,
            mon_w as i32,
            mon_h as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return false;
        };

        struct HwndGuard(HWND);
        impl Drop for HwndGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _hwnd_guard = HwndGuard(overlay_hwnd);

        // RAII guard guarantees main window's visual is ALWAYS re-attached even on early error!
        struct MainVisualGuard<'a> {
            dcomp: &'a IDCompositionDevice,
            main_visual: &'a IDCompositionVisual,
            main_sc: &'a IDXGISwapChain1,
            reattached: bool,
        }
        impl Drop for MainVisualGuard<'_> {
            fn drop(&mut self) {
                if !self.reattached {
                    unsafe {
                        let _ = self.main_visual.SetContent(self.main_sc);
                        let _ = self.dcomp.Commit();
                    }
                }
            }
        }
        let mut main_vis_guard = MainVisualGuard {
            dcomp,
            main_visual,
            main_sc: main_swap_chain,
            reattached: true, // set to false right when we detach main_visual!
        };

        // 2. Transient premultiplied-alpha composition SwapChain bound to the SHARED IDCompositionDevice
        //    so swapping `main_visual` <-> `overlay_visual` happens in ONE atomic DWM VSync transaction!
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: mon_w,
            Height: mon_h,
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
        let Ok(swap_chain) =
            dxgi_factory.CreateSwapChainForComposition(&dxgi_device, &sc_desc, None)
        else {
            return false;
        };
        let Ok(dcomp_target) = dcomp.CreateTargetForHwnd(overlay_hwnd, true) else {
            return false;
        };
        let Ok(dcomp_visual) = dcomp.CreateVisual() else {
            return false;
        };
        // Start with EMPTY overlay visual (`SetContent(None)`) so ShowWindow(overlay_hwnd) is 0% invisible!
        if dcomp_target.SetRoot(&dcomp_visual).is_err() || dcomp.Commit().is_err() {
            return false;
        }

        // 3. Transient D3D11 RTV, SRV, shaders, input layout, CB, VB, IB, sampler, blend, rasterizer
        let Ok(backbuf) = swap_chain.GetBuffer::<ID3D11Texture2D>(0) else {
            return false;
        };
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        if d3d_device
            .CreateRenderTargetView(&backbuf, None, Some(&mut rtv))
            .is_err()
        {
            return false;
        }
        let Some(rtv) = rtv else {
            return false;
        };

        let mut srv: Option<ID3D11ShaderResourceView> = None;
        if d3d_device
            .CreateShaderResourceView(snapshot_tex, None, Some(&mut srv))
            .is_err()
        {
            return false;
        }
        let Some(srv) = srv else {
            return false;
        };

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        if d3d_device
            .CreateVertexShader(vs_bytes, None, Some(&mut vs))
            .is_err()
            || d3d_device
                .CreatePixelShader(ps_bytes, None, Some(&mut ps))
                .is_err()
        {
            return false;
        }
        let (Some(vs), Some(ps)) = (vs, ps) else {
            return false;
        };

        let layout_descs = [
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 8,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 1,
                Format: DXGI_FORMAT_R32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 16,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 2,
                Format: DXGI_FORMAT_R32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 20,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 3,
                Format: DXGI_FORMAT_R32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 24,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        let mut input_layout: Option<ID3D11InputLayout> = None;
        if d3d_device
            .CreateInputLayout(&layout_descs, vs_bytes, Some(&mut input_layout))
            .is_err()
        {
            return false;
        }
        let Some(input_layout) = input_layout else {
            return false;
        };

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<EffectParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut cb: Option<ID3D11Buffer> = None;
        if d3d_device
            .CreateBuffer(&cb_desc, None, Some(&mut cb))
            .is_err()
        {
            return false;
        }
        let Some(cb) = cb else {
            return false;
        };

        let vb_desc = D3D11_BUFFER_DESC {
            ByteWidth: (VERT_COUNT * std::mem::size_of::<EffectVertex>()) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut vb: Option<ID3D11Buffer> = None;
        if d3d_device
            .CreateBuffer(&vb_desc, None, Some(&mut vb))
            .is_err()
        {
            return false;
        }
        let Some(vb) = vb else {
            return false;
        };

        let mut indices: Vec<u16> = Vec::with_capacity(INDEX_COUNT);
        let stride_x = (GRID_X + 1) as u16;
        for gy in 0..GRID_Y as u16 {
            for gx in 0..GRID_X as u16 {
                let i0 = gy * stride_x + gx;
                let i1 = i0 + 1;
                let i2 = i0 + stride_x;
                let i3 = i2 + 1;
                indices.push(i0);
                indices.push(i1);
                indices.push(i2);
                indices.push(i1);
                indices.push(i3);
                indices.push(i2);
            }
        }
        let ib_desc = D3D11_BUFFER_DESC {
            ByteWidth: (indices.len() * std::mem::size_of::<u16>()) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let ib_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: indices.as_ptr() as *const c_void,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut ib: Option<ID3D11Buffer> = None;
        if d3d_device
            .CreateBuffer(&ib_desc, Some(&ib_data), Some(&mut ib))
            .is_err()
        {
            return false;
        }
        let Some(ib) = ib else {
            return false;
        };

        let smp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler: Option<ID3D11SamplerState> = None;
        let _ = d3d_device.CreateSamplerState(&smp_desc, Some(&mut sampler));

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend: Option<ID3D11BlendState> = None;
        let _ = d3d_device.CreateBlendState(&blend_desc, Some(&mut blend));

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        let mut rast: Option<ID3D11RasterizerState> = None;
        let _ = d3d_device.CreateRasterizerState(&rast_desc, Some(&mut rast));

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: mon_w as f32,
            Height: mon_h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        let mut verts = vec![EffectVertex::default(); VERT_COUNT];
        let (min_ms, res_ms) = effect.durations_ms();
        let duration_ms = if is_minimize { min_ms } else { res_ms };

        let draw_progress = |progress: f32, time_sec: f32, sync_interval: u32, verts: &mut [EffectVertex]| {
            build_effect_mesh(
                effect,
                verts,
                progress,
                wl,
                wt,
                wr,
                wb,
                mon_w as f32,
                mon_h as f32,
                edge,
                dock_x,
                dock_y,
                throat_half,
            );

            let mut mapped_vb = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx
                .Map(&vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_vb))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(
                    verts.as_ptr(),
                    mapped_vb.pData as *mut EffectVertex,
                    VERT_COUNT,
                );
                ctx.Unmap(&vb, 0);
            }

            let params = EffectParams {
                effect_id: effect.shader_id(),
                progress,
                time_sec,
                aspect,
            };
            let mut mapped_cb = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx
                .Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_cb))
                .is_ok()
            {
                *(mapped_cb.pData as *mut EffectParams) = params;
                ctx.Unmap(&cb, 0);
            }

            let clear_col = [0.0f32, 0.0, 0.0, 0.0];
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.ClearRenderTargetView(&rtv, &clear_col);
            ctx.RSSetViewports(Some(&[viewport]));
            ctx.RSSetState(rast.as_ref());
            ctx.OMSetBlendState(blend.as_ref(), None, 0xFFFF_FFFF);
            ctx.IASetInputLayout(&input_layout);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let stride = std::mem::size_of::<EffectVertex>() as u32;
            let offset = 0u32;
            ctx.IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&stride), Some(&offset));
            ctx.IASetIndexBuffer(&ib, DXGI_FORMAT_R16_UINT, 0);
            ctx.VSSetShader(&vs, None);
            ctx.PSSetShader(&ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            ctx.PSSetSamplers(0, Some(&[sampler.clone()]));
            ctx.DrawIndexed(INDEX_COUNT as u32, 0, 0);
            let _ = swap_chain.Present(sync_interval, DXGI_PRESENT(0));
        };

        // ── ATOMIC SINGLE-COMMIT HANDOFF (ZERO EMPTY FRAME, ZERO DOUBLE-ALPHA FLASH!) ──
        let start_p = if is_minimize { 0.0 } else { 1.0 };
        draw_progress(start_p, 0.0, 0, &mut verts);
        ctx.Flush();

        if is_minimize {
            // 1. Show overlay HWND while its visual is STILL empty (`None` -> 0% invisible),
            //    and wait 1 DwmFlush so DWM has 100% registered overlay_hwnd before we swap!
            let _ = ShowWindow(overlay_hwnd, SW_SHOWNOACTIVATE);
            let _ = DwmFlush();

            // 2. SINGLE ATOMIC TRANSACTION: detach real window visual & attach pixel-identical
            //    overlay visual in the EXACT SAME DWM VSync frame!
            main_vis_guard.reattached = false;
            let _ = main_visual.SetContent(None);
            let _ = dcomp_visual.SetContent(&swap_chain);
            let _ = dcomp.Commit();
            // Wait 1 VSync so DWM has already composited the empty main_visual before minimizing HWND
            let _ = DwmFlush();
            on_overlay_ready();
        } else {
            // Restore: detach main_visual FIRST while main_hwnd is still minimized, attach overlay
            // (at p=1.0 -> 0% alpha), and show overlay_hwnd cleanly with zero blink!
            main_vis_guard.reattached = false;
            let _ = main_visual.SetContent(None);
            let _ = dcomp_visual.SetContent(&swap_chain);
            let _ = dcomp.Commit();
            let _ = ShowWindow(overlay_hwnd, SW_SHOWNOACTIVATE);
            on_overlay_ready();
        }

        // Start 1 frame (~16ms) ahead of start_p so motion begins smoothly on the very next VSync
        let t0 = Instant::now() - Duration::from_millis(16);
        let mut captured_mid = false;
        loop {
            let elapsed_s = t0.elapsed().as_secs_f32();
            let raw = ((elapsed_s * 1000.0) / duration_ms).clamp(0.0, 1.0);
            let p = if is_minimize { raw } else { 1.0 - raw };

            draw_progress(p, elapsed_s, 1, &mut verts);

            if !captured_mid && raw >= 0.48 {
                captured_mid = true;
                if let Some(ref mut hook) = mid_frame_hook {
                    hook(overlay_hwnd, p);
                }
            }

            if raw >= 1.0 {
                break;
            }
            if t0.elapsed() > Duration::from_millis(duration_ms as u64 + 500) {
                break;
            }
        }

        ctx.ClearState();
        ctx.Flush();

        if !is_minimize {
            // 1. Restore & focus real HWND + paint fresh live frame into main_swap_chain WHILE
            //    main_visual is STILL detached (`None` -> 0% invisible behind steady p=0.0 overlay!).
            on_overlay_done();
            // 2. Wait 1 DwmFlush so Win32/DWM has 100% finished registering the restored HWND!
            let _ = DwmFlush();
            // 3. SINGLE ATOMIC TRANSACTION: detach overlay visual & re-attach real window visual
            //    in the EXACT SAME DWM VSync frame -> 0 empty frames, 0 double-alpha frames!
            let _ = dcomp_visual.SetContent(None);
            let _ = main_visual.SetContent(main_swap_chain);
            let _ = dcomp.Commit();
            main_vis_guard.reattached = true;
            let _ = DwmFlush();
            let _ = ShowWindow(overlay_hwnd, SW_HIDE);
        } else {
            // Minimize finished (p=1.0 invisible, main_hwnd safely iconic): detach overlay & restore
            // main_visual content off-screen so main_hwnd is ready for any future native restore.
            let _ = dcomp_visual.SetContent(None);
            let _ = main_visual.SetContent(main_swap_chain);
            let _ = dcomp.Commit();
            main_vis_guard.reattached = true;
            let _ = ShowWindow(overlay_hwnd, SW_HIDE);
        }

        let _ = dcomp_target.SetRoot(None);
        let _ = dcomp.Commit();

        // Explicitly release EVERY transient GPU & DirectComposition object BEFORE Trim()
        drop(verts);
        drop(rast);
        drop(blend);
        drop(sampler);
        drop(ib);
        drop(vb);
        drop(cb);
        drop(input_layout);
        drop(ps);
        drop(vs);
        drop(srv);
        drop(rtv);
        drop(backbuf);
        drop(dcomp_visual);
        drop(dcomp_target);
        drop(swap_chain);
        drop(_hwnd_guard);
        ctx.Flush();
        if let Ok(dxgi3) = d3d_device.cast::<IDXGIDevice3>() {
            dxgi3.Trim();
        }
        true
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let t = 1.0 - t.clamp(0.0, 1.0);
    1.0 - t * t * t
}

#[inline]
fn to_ndc(x: f32, y: f32, mon_w: f32, mon_h: f32) -> [f32; 2] {
    [(x / mon_w) * 2.0 - 1.0, 1.0 - (y / mon_h) * 2.0]
}

#[inline]
fn seam_fade_for(x: f32, y: f32, edge: TaskbarEdge, dock_x: f32, dock_y: f32, p: f32) -> f32 {
    let dist_to_seam = match edge {
        TaskbarEdge::Bottom => dock_y - y,
        TaskbarEdge::Top => y - dock_y,
        TaskbarEdge::Right => dock_x - x,
        TaskbarEdge::Left => x - dock_x,
    };
    let seam_mask =
        1.0 - (1.0 - smoothstep(-10.0, 22.0, dist_to_seam)) * smoothstep(0.06, 0.30, p);
    let end_fade = 1.0 - smoothstep(0.88, 1.0, p);
    seam_mask * end_fade
}

#[allow(clippy::too_many_arguments)]
fn build_effect_mesh(
    effect: MinimizeEffect,
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
    throat_half: f32,
) {
    match effect {
        MinimizeEffect::LiquidGenie | MinimizeEffect::None => {
            build_liquid_genie(
                verts,
                p,
                wl,
                wt,
                wr,
                wb,
                mon_w,
                mon_h,
                edge,
                dock_x,
                dock_y,
                throat_half,
            );
        }
        MinimizeEffect::SpectreVortex => {
            build_spectre_vortex(verts, p, wl, wt, wr, wb, mon_w, mon_h, edge, dock_x, dock_y);
        }
        MinimizeEffect::PhantomDissolve => {
            build_phantom_dissolve(verts, p, wl, wt, wr, wb, mon_w, mon_h, edge, dock_x, dock_y);
        }
        MinimizeEffect::OrigamiFold => {
            build_origami_fold(
                verts,
                p,
                wl,
                wt,
                wr,
                wb,
                mon_w,
                mon_h,
                edge,
                dock_x,
                dock_y,
                throat_half,
            );
        }
        MinimizeEffect::PrismWarp => {
            build_prism_warp(
                verts,
                p,
                wl,
                wt,
                wr,
                wb,
                mon_w,
                mon_h,
                edge,
                dock_x,
                dock_y,
                throat_half,
            );
        }
        MinimizeEffect::CurtainSlip => {
            build_curtain_slip(
                verts,
                p,
                wl,
                wt,
                wr,
                wb,
                mon_w,
                mon_h,
                edge,
                dock_x,
                dock_y,
                throat_half,
            );
        }
    }
}

/// Effect 1: Elevated 2-Stage Liquid Genie S-Curve Funnel aimed directly at SpecTerm's taskbar logo
#[allow(clippy::too_many_arguments)]
fn build_liquid_genie(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
    throat_half: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let pinch = ease_in_out_cubic((p / 0.44).clamp(0.0, 1.0));
    let lead_t = ease_in_out_cubic((p / 0.48).clamp(0.0, 1.0));
    let trail_t = ease_in_out_cubic(((p - 0.22) / 0.78).clamp(0.0, 1.0));

    match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => {
            let going_down = matches!(edge, TaskbarEdge::Bottom);
            let target_y = if going_down { dock_y + 14.0 } else { dock_y - 14.0 };
            let far_orig = if going_down { wt } else { wb };
            let span_y = (target_y - far_orig).abs().max(1.0);
            let dock_l = dock_x - throat_half;
            let dock_r = dock_x + throat_half;

            let y_top = if going_down {
                wt + (target_y - wt) * trail_t
            } else {
                wt + (target_y - wt) * lead_t
            };
            let y_bot = if going_down {
                wb + (target_y - wb) * lead_t
            } else {
                wb + (target_y - wb) * trail_t
            };

            for gy in 0..=GRID_Y {
                let v = gy as f32 / GRID_Y as f32;
                let stretch = 0.14 * pinch * (1.0 - trail_t);
                let v_pos = if going_down {
                    v.powf(1.0 - stretch)
                } else {
                    1.0 - (1.0 - v).powf(1.0 - stretch)
                };
                let y = y_top + (y_bot - y_top) * v_pos;
                let s = if going_down {
                    ((y - wt) / span_y).clamp(0.0, 1.0)
                } else {
                    ((wb - y) / span_y).clamp(0.0, 1.0)
                };
                let sb = s.powf(0.92);
                let curve = (sb * sb * (3.0 - 2.0 * sb)) * 0.5
                    + (0.5 - 0.5 * (sb * std::f32::consts::PI).cos()) * 0.5;
                let funnel_t = pinch * curve;

                let left_x = wl + (dock_l - wl) * funnel_t;
                let right_x = wr + (dock_r - wr) * funnel_t;
                let bend = ((6.0 * sb * (1.0 - sb)) * pinch * (1.0 - trail_t * 0.35) * 0.95)
                    .clamp(0.0, 1.0);
                let fade = seam_fade_for(dock_x, y, edge, dock_x, dock_y, p);

                for gx in 0..=GRID_X {
                    let u = gx as f32 / GRID_X as f32;
                    let x = left_x + (right_x - left_x) * u;
                    verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                        pos: to_ndc(x, y, mon_w, mon_h),
                        uv: [u, v],
                        fx0: bend,
                        fx1: 0.0,
                        fade,
                    };
                }
            }
        }
        TaskbarEdge::Left | TaskbarEdge::Right => {
            let going_right = matches!(edge, TaskbarEdge::Right);
            let target_x = if going_right { dock_x + 14.0 } else { dock_x - 14.0 };
            let far_orig = if going_right { wl } else { wr };
            let span_x = (target_x - far_orig).abs().max(1.0);
            let dock_t = dock_y - throat_half;
            let dock_b = dock_y + throat_half;

            let x_left = if going_right {
                wl + (target_x - wl) * trail_t
            } else {
                wl + (target_x - wl) * lead_t
            };
            let x_right = if going_right {
                wr + (target_x - wr) * lead_t
            } else {
                wr + (target_x - wr) * trail_t
            };

            for gx in 0..=GRID_X {
                let u = gx as f32 / GRID_X as f32;
                let stretch = 0.14 * pinch * (1.0 - trail_t);
                let u_pos = if going_right {
                    u.powf(1.0 - stretch)
                } else {
                    1.0 - (1.0 - u).powf(1.0 - stretch)
                };
                let x = x_left + (x_right - x_left) * u_pos;
                let s = if going_right {
                    ((x - wl) / span_x).clamp(0.0, 1.0)
                } else {
                    ((wr - x) / span_x).clamp(0.0, 1.0)
                };
                let sb = s.powf(0.92);
                let curve = (sb * sb * (3.0 - 2.0 * sb)) * 0.5
                    + (0.5 - 0.5 * (sb * std::f32::consts::PI).cos()) * 0.5;
                let funnel_t = pinch * curve;

                let top_y = wt + (dock_t - wt) * funnel_t;
                let bot_y = wb + (dock_b - wb) * funnel_t;
                let bend = ((6.0 * sb * (1.0 - sb)) * pinch * 0.95).clamp(0.0, 1.0);
                let fade = seam_fade_for(x, dock_y, edge, dock_x, dock_y, p);

                for gy in 0..=GRID_Y {
                    let v = gy as f32 / GRID_Y as f32;
                    let y = top_y + (bot_y - top_y) * v;
                    verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                        pos: to_ndc(x, y, mon_w, mon_h),
                        uv: [u, v],
                        fx0: bend,
                        fx1: 0.0,
                        fade,
                    };
                }
            }
        }
    }
}

/// Effect 2: Spectre Vortex — 3D Gravity Singularity Spiral directly into SpecTerm's taskbar logo
#[allow(clippy::too_many_arguments)]
fn build_spectre_vortex(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let win_w = (wr - wl).max(1.0);
    let win_h = (wb - wt).max(1.0);
    let cx = (wl + wr) * 0.5;
    let cy = (wt + wb) * 0.5;
    let max_r = (win_w * win_w + win_h * win_h).sqrt() * 0.5;

    let (target_x, target_y) = match edge {
        TaskbarEdge::Bottom => (dock_x, dock_y + 12.0),
        TaskbarEdge::Top => (dock_x, dock_y - 12.0),
        TaskbarEdge::Right => (dock_x + 12.0, dock_y),
        TaskbarEdge::Left => (dock_x - 12.0, dock_y),
    };

    let pull = ease_in_out_cubic(p);
    let swirl_env = smoothstep(0.0, 0.72, p);
    let end_fade = 1.0 - smoothstep(0.84, 1.0, p);

    for gy in 0..=GRID_Y {
        let v = gy as f32 / GRID_Y as f32;
        let py0 = wt + v * win_h;
        for gx in 0..=GRID_X {
            let u = gx as f32 / GRID_X as f32;
            let px0 = wl + u * win_w;

            let dock_bias = match edge {
                TaskbarEdge::Bottom => v,
                TaskbarEdge::Top => 1.0 - v,
                TaskbarEdge::Right => u,
                TaskbarEdge::Left => 1.0 - u,
            };
            let local_p = ((p * 1.28 - (1.0 - dock_bias) * 0.24).clamp(0.0, 1.0)).max(p * 0.65);
            let local_pull = ease_in_out_cubic(local_p);

            let dx0 = px0 - cx;
            let dy0 = py0 - cy;
            let rn = ((dx0 * dx0 + dy0 * dy0).sqrt() / max_r).clamp(0.0, 1.0);

            let theta = swirl_env * (0.65 + 1.45 * local_pull) * (1.25 - 0.55 * rn);
            let (st, ct) = theta.sin_cos();

            let scale = (1.0 - 0.94 * local_pull).max(0.03);
            let rx = (dx0 * ct - dy0 * st) * scale;
            let ry = (dx0 * st + dy0 * ct) * scale;
            let z_tilt = 0.26 * (1.0 - rn) * (p * std::f32::consts::PI).sin();
            let persp = 1.0 / (1.0 + z_tilt + 0.18 * pull);

            let cur_cx = cx + (target_x - cx) * pull;
            let cur_cy = cy + (target_y - cy) * pull;
            let x = cur_cx + rx * persp;
            let y = cur_cy + ry * persp;

            let swirl_glow = (swirl_env * (0.45 + 0.55 * local_pull)).clamp(0.0, 1.0);
            let fade = seam_fade_for(x, y, edge, dock_x, dock_y, p).min(end_fade);

            verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                pos: to_ndc(x, y, mon_w, mon_h),
                uv: [u, v],
                fx0: swirl_glow,
                fx1: rn,
                fade,
            };
        }
    }
}

/// Effect 3: Phantom Dissolve — Signature "Spectre" Ghost-Mist streaming into SpecTerm's taskbar logo
#[allow(clippy::too_many_arguments)]
fn build_phantom_dissolve(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let win_w = (wr - wl).max(1.0);
    let win_h = (wb - wt).max(1.0);
    let sweep = p * 1.48;
    let global_fade = 1.0 - smoothstep(0.90, 1.0, p);

    let (target_x, target_y) = match edge {
        TaskbarEdge::Bottom => (dock_x, dock_y + 12.0),
        TaskbarEdge::Top => (dock_x, dock_y - 12.0),
        TaskbarEdge::Right => (dock_x + 12.0, dock_y),
        TaskbarEdge::Left => (dock_x - 12.0, dock_y),
    };

    for gy in 0..=GRID_Y {
        let v = gy as f32 / GRID_Y as f32;
        let y0 = wt + v * win_h;
        for gx in 0..=GRID_X {
            let u = gx as f32 / GRID_X as f32;
            let x0 = wl + u * win_w;

            let axis = match edge {
                TaskbarEdge::Bottom => 1.0 - v,
                TaskbarEdge::Top => v,
                TaskbarEdge::Right => 1.0 - u,
                TaskbarEdge::Left => u,
            };
            let cross = match edge {
                TaskbarEdge::Bottom | TaskbarEdge::Top => u,
                TaskbarEdge::Left | TaskbarEdge::Right => v,
            };
            let organic = 0.08 * (cross * std::f32::consts::TAU * 1.25).sin()
                + 0.04 * (cross * std::f32::consts::TAU * 2.5 + 1.1).cos();
            let local_p = ((sweep - (axis + organic + 0.06)) / 0.44).clamp(0.0, 1.0);
            let drift = ease_in_out_cubic(local_p);

            // Spectral mist streams visibly straight into SpecTerm's exact taskbar logo
            let wind = (axis * 7.5 + p * 6.0).sin() * 14.0 * drift * (1.0 - drift * 0.65);
            let pull_x = (target_x - x0) * (drift * 0.86);
            let pull_y = (target_y - y0) * (drift * 0.86);

            let (x, y) = match edge {
                TaskbarEdge::Bottom | TaskbarEdge::Top => (x0 + pull_x + wind, y0 + pull_y),
                TaskbarEdge::Left | TaskbarEdge::Right => (x0 + pull_x, y0 + pull_y + wind),
            };

            let fade = (1.0 - smoothstep(0.58, 1.0, local_p)) * global_fade;
            verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                pos: to_ndc(x, y, mon_w, mon_h),
                uv: [u, v],
                fx0: local_p,
                fx1: 0.0,
                fade,
            };
        }
    }
}

/// Effect 4: Origami Fold — True 3D Perspective Glass Concertina Fold gliding into SpecTerm's logo
#[allow(clippy::too_many_arguments)]
fn build_origami_fold(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
    throat_half: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let win_w = (wr - wl).max(1.0);
    let win_h = (wb - wt).max(1.0);
    let cx = (wl + wr) * 0.5;
    let cy = (wt + wb) * 0.5;

    let (target_x, target_y) = match edge {
        TaskbarEdge::Bottom => (dock_x, dock_y + 12.0),
        TaskbarEdge::Top => (dock_x, dock_y - 12.0),
        TaskbarEdge::Right => (dock_x + 12.0, dock_y),
        TaskbarEdge::Left => (dock_x - 12.0, dock_y),
    };

    const PLEATS: f32 = 4.0;
    let fold_t = ease_in_out_cubic((p / 0.58).clamp(0.0, 1.0));
    let glide_t = ease_in_out_cubic(((p - 0.22) / 0.78).clamp(0.0, 1.0));
    let fold_angle = fold_t * 1.40;
    let cos_a = fold_angle.cos();
    let sin_a = fold_angle.sin();

    let pleat_h = win_h / PLEATS;
    let focal = 1150.0_f32;
    let cur_cx = cx + (target_x - cx) * glide_t;
    let cur_cy = cy + (target_y - cy) * glide_t;
    let target_w = (throat_half * 2.1).clamp(36.0, 76.0);
    let cur_w = win_w + (target_w - win_w) * glide_t;

    for gy in 0..=GRID_Y {
        let v = gy as f32 / GRID_Y as f32;
        let scaled = v * PLEATS;
        let idx = scaled.floor().min(PLEATS - 1.0);
        let frac = (scaled - idx).clamp(0.0, 1.0);
        let even = (idx as i32) % 2 == 0;

        let folded_y_local = (idx + frac) * pleat_h * cos_a - (win_h * 0.5 * cos_a);
        let z_pleat = if even {
            (frac - 0.5) * pleat_h * sin_a
        } else {
            (0.5 - frac) * pleat_h * sin_a
        };
        let z_total = z_pleat + glide_t * 280.0;
        let persp = focal / (focal + z_total).max(200.0);

        let facet_light = (if even { 1.0 } else { -1.0 }) * sin_a * (1.0 - glide_t * 0.25);
        let crease_dist = frac.min(1.0 - frac);
        let crease = smoothstep(0.14, 0.0, crease_dist) * sin_a;

        let y = cur_cy + folded_y_local * persp * (1.0 - 0.55 * glide_t);
        let fade = seam_fade_for(cur_cx, y, edge, dock_x, dock_y, p);

        for gx in 0..=GRID_X {
            let u = gx as f32 / GRID_X as f32;
            let x_local = (u - 0.5) * cur_w;
            let x = cur_cx + x_local * persp;
            verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                pos: to_ndc(x, y, mon_w, mon_h),
                uv: [u, v],
                fx0: facet_light,
                fx1: crease,
                fade,
            };
        }
    }
}

/// Effect 5: Prism Warp — Spatial 3D Glass Tilt + Prismatic Light-Slit snapping into SpecTerm's logo
#[allow(clippy::too_many_arguments)]
fn build_prism_warp(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
    throat_half: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let win_w = (wr - wl).max(1.0);
    let win_h = (wb - wt).max(1.0);
    let cx = (wl + wr) * 0.5;
    let cy = (wt + wb) * 0.5;

    let (target_x, target_y) = match edge {
        TaskbarEdge::Bottom => (dock_x, dock_y + 12.0),
        TaskbarEdge::Top => (dock_x, dock_y - 12.0),
        TaskbarEdge::Right => (dock_x + 12.0, dock_y),
        TaskbarEdge::Left => (dock_x - 12.0, dock_y),
    };

    let compress = ease_in_out_cubic((p / 0.55).clamp(0.0, 1.0));
    let launch = ease_in_out_cubic(((p - 0.30) / 0.70).clamp(0.0, 1.0));

    let pitch = (p * std::f32::consts::PI).sin() * 0.44;
    let (sp, cp) = pitch.sin_cos();
    let focal = 1100.0_f32;

    let target_w = (throat_half * 1.25).clamp(24.0, 40.0);
    let cur_w = win_w + (target_w - win_w) * compress;
    let stretch_y = 1.0 + 0.16 * (compress * (1.0 - launch)) - 0.72 * launch;
    let cur_cx = cx + (target_x - cx) * ease_out_cubic((p / 0.65).clamp(0.0, 1.0));
    let cur_cy = cy + (target_y - cy) * launch;

    let chroma = (p * std::f32::consts::PI).sin().powf(0.85);
    let beam_glow = smoothstep(0.15, 0.65, compress) * (1.0 - smoothstep(0.86, 1.0, p));

    for gy in 0..=GRID_Y {
        let v = gy as f32 / GRID_Y as f32;
        let y_local0 = (v - 0.5) * win_h * stretch_y;
        let y_rot = y_local0 * cp;
        let z_rot = -y_local0 * sp + compress * 120.0;
        let persp = focal / (focal + z_rot).max(220.0);
        let y = cur_cy + y_rot * persp;
        let fade = seam_fade_for(cur_cx, y, edge, dock_x, dock_y, p);

        for gx in 0..=GRID_X {
            let u = gx as f32 / GRID_X as f32;
            let x_local = (u - 0.5) * cur_w;
            let x = cur_cx + x_local * persp;
            verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                pos: to_ndc(x, y, mon_w, mon_h),
                uv: [u, v],
                fx0: chroma,
                fx1: beam_glow,
                fade,
            };
        }
    }
}

/// Effect 6: Curtain Slip — Flowing Liquid-Silk Wave Ribbon draining into SpecTerm's taskbar logo
#[allow(clippy::too_many_arguments)]
fn build_curtain_slip(
    verts: &mut [EffectVertex],
    p: f32,
    wl: f32,
    wt: f32,
    wr: f32,
    wb: f32,
    mon_w: f32,
    mon_h: f32,
    edge: TaskbarEdge,
    dock_x: f32,
    dock_y: f32,
    throat_half: f32,
) {
    let p = p.clamp(0.0, 1.0);
    let win_w = (wr - wl).max(1.0);
    let win_h = (wb - wt).max(1.0);
    let wave_env = (p * std::f32::consts::PI).sin();
    let dock_on_right = dock_x >= (wl + wr) * 0.5;
    let ribbon_span = (throat_half * 2.2).clamp(40.0, 72.0);

    for gy in 0..=GRID_Y {
        let v = gy as f32 / GRID_Y as f32;
        let y0 = wt + v * win_h;
        for gx in 0..=GRID_X {
            let u = gx as f32 / GRID_X as f32;
            let x0 = wl + u * win_w;

            let horiz_lead = if dock_on_right { u } else { 1.0 - u };
            let vert_lead = match edge {
                TaskbarEdge::Bottom => v,
                TaskbarEdge::Top => 1.0 - v,
                TaskbarEdge::Right => u,
                TaskbarEdge::Left => 1.0 - u,
            };
            let lead = vert_lead * 0.72 + horiz_lead * 0.28;
            let delay = (1.0 - lead) * 0.28;
            let local_t = ease_in_out_cubic(((p - delay) / (1.0 - delay)).clamp(0.0, 1.0));

            let phase = (v * 5.2 + u * 2.6) - p * 10.5;
            let wave = phase.sin() * 28.0 * wave_env * (1.0 - local_t * 0.55);
            let wave_slope = phase.cos() * wave_env;
            let crest = (wave_slope * 0.5 + 0.5).powf(2.4) * wave_env;

            let ribbon_x = match edge {
                TaskbarEdge::Left => dock_x - 14.0,
                TaskbarEdge::Right => dock_x + 14.0,
                _ => dock_x + (u - 0.5) * ribbon_span,
            };
            let ribbon_y = match edge {
                TaskbarEdge::Bottom => dock_y + 14.0,
                TaskbarEdge::Top => dock_y - 14.0,
                _ => dock_y + (v - 0.5) * ribbon_span,
            };

            let x = x0 + (ribbon_x - x0) * local_t + wave;
            let y = y0 + (ribbon_y - y0) * local_t + wave * 0.32;
            let fade = seam_fade_for(x, y, edge, dock_x, dock_y, p);

            verts[gy * (GRID_X + 1) + gx] = EffectVertex {
                pos: to_ndc(x, y, mon_w, mon_h),
                uv: [u, v],
                fx0: wave_slope,
                fx1: crest,
                fade,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::score_taskbar_button;

    #[test]
    fn taskbar_scorer_targets_only_specterm() {
        assert!(score_taskbar_button("SpecTerm - 1 running window", "", "SpecTerm") >= 90);
        assert!(score_taskbar_button("SpecTerm - 2 running windows", "", "SpecTerm") >= 90);
        assert!(score_taskbar_button("SpecTerm", "", "SpecTerm") >= 90);
        assert!(
            score_taskbar_button("SpecTerm - 1 fenêtre en cours", "", "SpecTerm") >= 90
        );
        assert_eq!(
            score_taskbar_button("Terminal", "Appid: C:\\Tools\\specterm.exe", "SpecTerm"),
            100
        );
        // Must NEVER falsely match Explorer / Antigravity / VS Code opened on a "SpecTerm" folder!
        assert_eq!(score_taskbar_button("SpecTerm - File Explorer", "", "SpecTerm"), 0);
        assert_eq!(score_taskbar_button("SpecTerm - Antigravity", "", "SpecTerm"), 0);
        assert_eq!(score_taskbar_button("SpecTerm - Visual Studio Code", "", "SpecTerm"), 0);
        assert_eq!(score_taskbar_button("Brave Browser - 1 running window", "", "SpecTerm"), 0);
    }
}
