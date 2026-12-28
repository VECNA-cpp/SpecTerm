<div align="center">

<img src="icon.png" alt="SpecTerm Logo" width="96" height="96" />

# SpecTerm

**A super lightweight, blazing-fast Linux-style Bash terminal for Windows — written in pure native Rust with zero Electron or WebView2.**

[![Release](https://img.shields.io/github/v/release/VECNA-cpp/SpecTerm?style=for-the-badge&color=5B85AA&labelColor=181A1E)](https://github.com/VECNA-cpp/SpecTerm/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-Native%20Win32-E06C75?style=for-the-badge&logo=rust&logoColor=white&labelColor=181A1E)](native/)
[![GPU](https://img.shields.io/badge/GPU-Direct3D%2011%20%2B%20DComp-4EC9B0?style=for-the-badge&labelColor=181A1E)](#architecture)
[![Windows](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-5B85AA?style=for-the-badge&logo=windows&logoColor=white&labelColor=181A1E)](https://github.com/VECNA-cpp/SpecTerm/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-98C379?style=for-the-badge&labelColor=181A1E)](LICENSE)

<br />

<a href="https://github.com/VECNA-cpp/SpecTerm/releases/latest"><strong>Download SpecTerm v1.0.0 (Installer &amp; Portable) &rarr;</strong></a>

<br /><br />

<img src="assets/hero.png" alt="SpecTerm Hero Showcase" width="100%" />

</div>

---

## Why SpecTerm?

Built to bring the **fast, clean Linux Bash terminal experience straight to Windows**—without heavy Electron/WebView2 wrappers burning hundreds of megabytes of RAM, and without fighting clunky default Windows consoles.

**SpecTerm** ships ready to run with a bundled **Bash engine** (authentic Linux/GNU `ls`, instant zero-fork prompt, persistent Bash history, plus optional PowerShell, CMD, and WSL tabs) powered by **pure native Rust, Direct3D 11, DirectComposition, Direct2D, DirectWrite 5**, `alacritty_terminal`, and Microsoft's modern **OpenConsole ConPTY**—staying super lightweight (**~6 MB binary**, **~38 MB RAM**) with 60 FPS smoky glass and GPU polish.

---

## Feature Highlights

### 1. Frosted-Glass Context Menu & 6 Hardware GPU Minimize Transitions
Right-click anywhere inside the terminal for instant access to Copy, Paste, Clear, Find, Split Panes, Shell Profiles, Explorer Integration, and a permanent **`Minimize Effect`** submenu featuring **6 custom HLSL GPU transitions** (plus `None` for stock Windows behavior):

| Effect | Style |
| :--- | :--- |
| **Liquid Genie** *(Default)* | 2-stage S-curve funnel pouring smoothly into SpecTerm's taskbar icon |
| **Spectre Vortex** | 3D gravity singularity spiral into the taskbar |
| **Phantom Dissolve** | Ghost-mist particle dissolve streaming into the logo |
| **Origami Fold** | 3D perspective glass concertina pleat |
| **Prism Warp** | Spatial 3D tilt with chromatic RGB light-slit snap |
| **Curtain Slip** | Liquid-silk wave ribbon drain |
| **None** | Instant native Windows minimize |

- **Smart Live Taskbar Tracking:** Dynamically locates SpecTerm's live taskbar icon position on every minimize and restore—even if you drag or reorder SpecTerm on the Windows 10 or Windows 11 taskbar.
- **Zero Permanent RAM Overhead:** Shader textures and compiler modules are released and DXGI memory is trimmed immediately after each transition finishes.
- **Atomic Single-Commit Handoff:** Shares one `IDCompositionDevice` between the main terminal and transition overlay for zero flicker on minimize and restore.

<div align="center">
  <img src="assets/context-menu.png" alt="SpecTerm Frosted-Glass Context Menu and Minimize Effects" width="100%" />
</div>

---

### 2. Binary Split Panes, Floating Regex Search & TrueColor GPU Rendering
- **Binary Split Panes:** Split horizontally or vertically as deep as you need with draggable 1px dividers and independent shells per pane.
- **Floating Search Pill (`Ctrl+Shift+F`):** Live case-sensitive and regex search with match highlighting and instant jump navigation.
- **Full Unicode, CJK, Emoji & TrueColor:** 24-bit RGB, italic/bold/underline, combining accents, box-drawing, and bundled offline **Fira Code**, **Inter**, and **Noto Sans Symbols 2** fonts embedded directly inside `specterm.exe` (no Windows font installation required).
- **Multi-Shell Ready:** Ships with a bundled **Git Bash** engine out of the box, plus one-click tabs for **PowerShell**, **Command Prompt**, and **WSL Linux**.

<div align="center">
  <img src="assets/split-panes.png" alt="SpecTerm Split Panes, TrueColor Unicode, and Floating Search" width="100%" />
</div>

---

### 3. Smart Native Resize Engine (Zero Glitches, Zero Font Zoom-Out)
Resizing on Windows ConPTY + Bash normally breaks everything—duplicating prompts, erasing headers, chopping `ls` filenames mid-word, and swallowing the first keystroke typed afterward. SpecTerm fixes all of it natively in [`smart_resize.rs`](native/src/smart_resize.rs):

- **Dynamic `ls` Re-Columnization:** Shrink or widen your window at any time and every interactive `ls` table on screen reorganizes into aligned columns with preserved colors and spaces inside filenames—no more `Video` / `s` or `One` / `Drive` mid-word splits.
- **Zero Duplicate Prompts & Header Survival:** Synchronizes GNU Readline's vertical cursor offset across `SIGWINCH` so shrinking never duplicates `┗━$ ` lines and widening never overwrites `┏━◤SPECTRE` headers.
- **Adaptive Single-Line Symbol Header:** Long paths smoothly compact (`~/…/SpecTerm` → `┏━◤SPECTRE─(SpecTerm)`) on narrow windows and expand back when widened.
- **Zero Swallowed First Keystrokes:** Absorbs MSYS2's delayed `SIGWINCH` wakeup automatically so commands typed right after resizing never drop their first letter.
- **60 FPS Live Dragging:** Reflows smoothly while dragging window edges or split dividers without spamming `SIGWINCH`, committing one atomic PTY sync on release.

---

## Download & Install

Grab the latest release from [**GitHub Releases**](https://github.com/VECNA-cpp/SpecTerm/releases/latest):

| Package | Size | Best For | What's Included |
| :--- | :--- | :--- | :--- |
| **`SpecTerm-Setup.exe`** | ~135 MB | Daily Windows use *(Recommended)* | Interactive destination picker, **custom Symbol Header username wizard** with live preview, `"Open in SpecTerm"` Explorer right-click menu, Desktop/Start Menu shortcuts, and clean uninstaller. |
| **`SpecTerm-Portable.zip`** | ~173 MB | USB drives / zero-trace use | Extract anywhere and run `specterm.exe`. Keeps `config.json`, `.spectre_rc`, ConPTY, embedded fonts, and full Git Bash completely inside the folder with zero Registry entries. |

> **Why is the download ~135–173 MB?**
> SpecTerm itself is super lightweight (**~6 MB**), but we bundle a full **Git Bash** engine inside so SpecTerm works right out of the box on any Windows PC—even if Git isn't installed.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+Shift+T` | Open new tab |
| `Ctrl+Shift+W` | Close active pane / tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+1` – `Ctrl+9` | Jump directly to tab 1–9 |
| `Alt+Shift+D` | Split pane right (vertical) |
| `Alt+Shift+-` | Split pane down (horizontal) |
| `Alt+Arrow Keys` | Move focus between split panes |
| `Ctrl+Shift+F` | Open floating search bar (supports regex & case toggle) |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / Paste (also available via right-click menu) |
| `Ctrl+L` | Clear viewport & scrollback cleanly |
| `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Zoom font size in / out / reset |
| `Ctrl+Click` | Open URLs and file paths directly |

---

## Configuration

- **Installed mode:** `~/.config/specterm/config.json` (auto-reloads live when edited)
- **Portable mode:** `config.json` right next to `specterm.exe`

```json
{
  "fontSize": 14,
  "glassOpacity": 0.86,
  "scrollback": 5000,
  "defaultShell": "git-bash",
  "inheritCwd": true,
  "confirmCloseBusyTab": true,
  "minimizeEffect": "liquid-genie",
  "promptName": "VECNA"
}
```

- `promptName`: Letters, numbers, and `_` only (max 16 chars, no spaces)—replaces the handle in your `┏━◤SPECTRE◀─⟨UserⓈNAME⟩` symbol header.
- `minimizeEffect`: `"liquid-genie"` | `"spectre-vortex"` | `"phantom-dissolve"` | `"origami-fold"` | `"prism-warp"` | `"curtain-slip"` | `"none"`.

---

## Architecture

```text
SpecTerm/
├── native/
│   ├── src/
│   │   ├── main.rs            # Frameless Win32 event loop, tabs, menus, shortcuts
│   │   ├── renderer.rs        # Direct3D 11 + DirectComposition + Direct2D + DirectWrite 5
│   │   ├── genie.rs           # 6 HLSL GPU minimize/restore transitions + taskbar tracker
│   │   ├── session.rs         # Lock-free PTY reader thread + alacritty_terminal VTE
│   │   ├── smart_resize.rs    # Smart reflow, dynamic ls columns & Readline cursor sync
│   │   ├── conpty_backend.rs  # Dynamic OpenConsole ConPTY loader + Win32 Job Objects
│   │   ├── shell.rs           # Shell discovery (Git Bash, PowerShell, CMD, WSL) & .spectre_rc
│   │   ├── layout.rs          # Binary split-pane tree, floating pills & hit-testing
│   │   ├── input.rs           # VT/xterm key encoding, mouse reporting & shortcuts
│   │   └── config.rs          # Hot-reloaded config, portable mode & HKCU context menu
│   ├── fonts/                 # Embedded Fira Code, Inter & Noto Sans Symbols 2
│   └── build.rs               # Icon + Windows VERSIONINFO embedding + ConPTY staging
├── conpty/                    # Bundled Microsoft OpenConsole conpty.dll + OpenConsole.exe
├── installer/                 # Inno Setup 6 script (SpecTerm.iss), icons & release packager
├── assets/                    # README showcase imagery
└── .spectre_rc                # Zero-fork stealth-fighter prompt & GNU ls integration
```

---

## Building From Source

### Prerequisites
- Windows 10 (1809+) or Windows 11 x64
- [Rust toolchain](https://rustup.rs/) (`cargo`)
- *(Optional, for building `SpecTerm-Setup.exe`)* [Inno Setup 6](https://jrsoftware.org/isinfo.php) and [PortableGit](https://git-scm.com/downloads/win) extracted into `git-bash/`

### Compile & Run
```powershell
cd native
cargo test --bin specterm
cargo build --release
```
The compiled binary is output to `native/target/release/specterm.exe` (with `conpty/` staged alongside it automatically).

### Build Portable ZIP & Windows Installer
Place PortableGit into `git-bash/` at the repo root, then run:
```powershell
powershell -ExecutionPolicy Bypass -File installer\build_releases.ps1
```
This outputs `release/SpecTerm-Portable/`, `release/SpecTerm-Portable.zip`, and `release/SpecTerm-Setup.exe`.

---

## License

Released under the [MIT License](LICENSE).

