//! Shell profile discovery, `.spectre_rc` synchronization, CWD normalization,
//! Win32 elevation check, Unicode clipboard, drag-and-drop quoting, and URL/file openers.

use crate::conpty_backend::SpawnSpec;
use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

pub const SPECTRE_RC_VERSION_MARKER: &str = "# SPECTRE_RC_VERSION=21";

#[derive(Debug, Clone)]
pub struct ShellProfileInfo {
    pub id: String,
    pub label: String,
    pub available: bool,
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| {
            let drv = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            let mut p = PathBuf::from(drv);
            p.push(path);
            Some(p)
        })
        .filter(|p| p.is_dir())
}

pub fn resolve_default_cwd() -> Option<PathBuf> {
    let home = home_dir()?;
    let docs = home.join("Documents");
    let workspace = docs.join("SpecTerm");
    if !workspace.exists() {
        let _ = std::fs::create_dir_all(&workspace);
    }
    if workspace.is_dir() {
        Some(workspace)
    } else {
        Some(home)
    }
}

pub fn find_in_path(exe_name: &str, skip_system32: bool) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            if skip_system32 {
                let lower = candidate.to_string_lossy().to_ascii_lowercase();
                if lower.contains(r"\windows\system32\") {
                    continue;
                }
            }
            return Some(candidate);
        }
    }
    None
}

fn find_local_git_bash() -> Option<PathBuf> {
    let rel = Path::new("git-bash").join("bin").join("bash.exe");
    let mut roots: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..6 {
            if let Some(d) = dir {
                roots.push(d.to_path_buf());
                dir = d.parent();
            } else {
                break;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.clone());
        if let Some(p) = cwd.parent() {
            roots.push(p.to_path_buf());
        }
    }
    if let Some(ws_root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        roots.push(ws_root.to_path_buf());
    }

    for root in roots {
        let candidate = root.join(&rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn find_git_bash() -> Option<PathBuf> {
    if let Some(local) = find_local_git_bash() {
        return Some(local);
    }
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Git\bin\bash.exe"),
    ];
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join(r"Programs\Git\bin\bash.exe"));
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        candidates.push(PathBuf::from(user_profile).join(r"scoop\apps\git\current\bin\bash.exe"));
    }
    for path in candidates {
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_path("bash.exe", true)
}

pub fn find_powershell() -> Option<PathBuf> {
    find_in_path("pwsh.exe", false)
        .or_else(|| find_in_path("powershell.exe", false))
        .or_else(|| {
            let p = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
            p.is_file().then_some(p)
        })
}

pub fn find_cmd() -> PathBuf {
    find_in_path("cmd.exe", false)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"))
}

pub fn find_wsl() -> Option<PathBuf> {
    let sys = PathBuf::from(r"C:\Windows\System32\wsl.exe");
    if sys.is_file() {
        Some(sys)
    } else {
        find_in_path("wsl.exe", false)
    }
}

pub fn available_shell_profiles() -> Vec<ShellProfileInfo> {
    vec![
        ShellProfileInfo {
            id: "git-bash".into(),
            label: "Git Bash".into(),
            available: find_git_bash().is_some(),
        },
        ShellProfileInfo {
            id: "powershell".into(),
            label: if find_in_path("pwsh.exe", false).is_some() {
                "PowerShell 7".into()
            } else {
                "PowerShell".into()
            },
            available: find_powershell().is_some(),
        },
        ShellProfileInfo {
            id: "cmd".into(),
            label: "Command Prompt".into(),
            available: true,
        },
        ShellProfileInfo {
            id: "wsl".into(),
            label: "WSL Linux".into(),
            available: find_wsl().is_some(),
        },
    ]
}

pub fn ensure_spectre_rc() -> Option<PathBuf> {
    let target_dir = crate::config::portable_dir().or_else(home_dir)?;
    let user_rc_path = target_dir.join(".spectre_rc");
    let bundled_rc_content = include_str!("../../.spectre_rc");

    let needs_write = match std::fs::read_to_string(&user_rc_path) {
        Ok(existing) => !existing.contains(SPECTRE_RC_VERSION_MARKER),
        Err(_) => true,
    };

    if needs_write {
        if user_rc_path.exists() {
            let backup = target_dir.join(".spectre_rc.v1.bak");
            let _ = std::fs::copy(&user_rc_path, backup);
        }
        let _ = std::fs::write(&user_rc_path, bundled_rc_content);
    }

    user_rc_path.exists().then_some(user_rc_path)
}

pub fn normalize_cwd(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("file://") {
        if let Some(idx) = rest.find('/') {
            let after_host = &rest[idx..];
            if after_host.len() >= 3
                && after_host.as_bytes()[0] == b'/'
                && after_host.as_bytes()[2] == b':'
            {
                &after_host[1..]
            } else {
                after_host
            }
        } else {
            rest
        }
    } else {
        trimmed
    };

    let candidate = if stripped.len() >= 2
        && stripped.as_bytes()[0] == b'/'
        && stripped.as_bytes()[1].is_ascii_alphabetic()
        && (stripped.len() == 2 || stripped.as_bytes()[2] == b'/')
    {
        let drv = (stripped.as_bytes()[1] as char).to_ascii_uppercase();
        let rest = if stripped.len() > 2 {
            stripped[2..].replace('/', "\\")
        } else {
            "\\".to_string()
        };
        PathBuf::from(format!("{drv}:{rest}"))
    } else {
        PathBuf::from(stripped.replace('/', "\\"))
    };

    candidate.is_dir().then_some(candidate)
}

pub fn build_spawn_spec(
    shell_profile: &str,
    cwd: Option<PathBuf>,
    rows: u16,
    cols: u16,
    prompt_name: &str,
) -> SpawnSpec {
    let is_admin = if is_process_elevated() { "1" } else { "0" };
    let clean_host = crate::config::sanitize_prompt_name(prompt_name);

    let mut env: Vec<(OsString, OsString)> = vec![
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
        ("TERM_PROGRAM".into(), "SpecTerm".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("LC_ALL".into(), "C.UTF-8".into()),
        ("PYTHONUTF8".into(), "1".into()),
        ("PYTHONIOENCODING".into(), "utf-8".into()),
        ("SPECTRE_IS_ADMIN".into(), is_admin.into()),
        ("SPECTRE_PROMPT_HOST".into(), clean_host.into()),
    ];

    let profile = shell_profile.to_ascii_lowercase();
    let effective_cwd = cwd.or_else(resolve_default_cwd);

    if profile == "powershell" {
        if let Some(ps) = find_powershell() {
            return SpawnSpec {
                program: ps,
                args: vec!["-NoLogo".into()],
                cwd: effective_cwd,
                env,
                rows,
                cols,
            };
        }
    } else if profile == "cmd" {
        return SpawnSpec {
            program: find_cmd(),
            args: vec!["/K".into(), "chcp 65001 >nul".into()],
            cwd: effective_cwd,
            env,
            rows,
            cols,
        };
    } else if profile == "wsl" {
        if let Some(wsl) = find_wsl() {
            return SpawnSpec {
                program: wsl,
                args: Vec::new(),
                cwd: effective_cwd,
                env,
                rows,
                cols,
            };
        }
    }

    // Default: Git Bash (direct `usr/bin/bash.exe` skips ~190ms wrapper stub)
    if let Some(bash_path) = find_git_bash() {
        let git_root = bash_path
            .parent()
            .filter(|p| {
                p.file_name()
                    .map(|n| n.eq_ignore_ascii_case("bin"))
                    .unwrap_or(false)
            })
            .and_then(|p| p.parent());

        let direct_usr_bash = git_root
            .map(|r| r.join("usr").join("bin").join("bash.exe"))
            .filter(|p| p.is_file());

        let (spawn_exe, prepended_root) = match (direct_usr_bash, git_root) {
            (Some(usr_bash), Some(root)) => (usr_bash, Some(root.to_path_buf())),
            _ => (bash_path, None),
        };

        env.push(("CHERE_INVOKING".into(), "1".into()));

        if let Some(root) = prepended_root {
            let ucrt_bin = root.join("ucrt64").join("bin");
            let mingw_bin = root.join("mingw64").join("bin");
            let usr_bin = root.join("usr").join("bin");
            let cmd_bin = root.join("cmd");

            let mut extra_paths: Vec<PathBuf> = Vec::new();
            if ucrt_bin.is_dir() {
                env.push(("MSYSTEM".into(), "UCRT64".into()));
                extra_paths.push(ucrt_bin);
            } else if mingw_bin.is_dir() {
                env.push(("MSYSTEM".into(), "MINGW64".into()));
                extra_paths.push(mingw_bin);
            }
            if usr_bin.is_dir() {
                extra_paths.push(usr_bin);
            }
            if cmd_bin.is_dir() {
                extra_paths.push(cmd_bin);
            }
            if !extra_paths.is_empty() {
                let mut combined = extra_paths;
                if let Some(existing) = std::env::var_os("PATH") {
                    combined.extend(std::env::split_paths(&existing));
                }
                if let Ok(joined) = std::env::join_paths(combined) {
                    env.push(("PATH".into(), joined));
                }
            }
            if std::env::var_os("HOME").is_none() {
                if let Some(home) = home_dir() {
                    env.push(("HOME".into(), home.into_os_string()));
                }
            }
        }

        let mut args: Vec<OsString> = Vec::new();
        if let Some(rc_path) = ensure_spectre_rc() {
            let path_str = rc_path.to_string_lossy().replace('\\', "/");
            args.push("--rcfile".into());
            args.push(path_str.into());
            args.push("-i".into());
        } else {
            args.push("--login".into());
            args.push("-i".into());
        }

        return SpawnSpec {
            program: spawn_exe,
            args,
            cwd: effective_cwd,
            env,
            rows,
            cols,
        };
    }

    if let Some(ps) = find_powershell() {
        SpawnSpec {
            program: ps,
            args: vec!["-NoLogo".into()],
            cwd: effective_cwd,
            env,
            rows,
            cols,
        }
    } else {
        SpawnSpec {
            program: find_cmd(),
            args: vec!["/K".into(), "chcp 65001 >nul".into()],
            cwd: effective_cwd,
            env,
            rows,
            cols,
        }
    }
}

pub fn format_shell_quoted_path(raw: &str, shell: &str) -> String {
    if shell.eq_ignore_ascii_case("git-bash") || shell.eq_ignore_ascii_case("wsl") {
        let mut s = raw.replace('\\', "/");
        if s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic() {
            let drv = (s.as_bytes()[0] as char).to_ascii_lowercase();
            let rest = &s[2..];
            if shell.eq_ignore_ascii_case("wsl") {
                s = format!("/mnt/{drv}{rest}");
            } else {
                s = format!("/{drv}{rest}");
            }
        }
        let escaped = s.replace('\'', "'\\''");
        format!("'{escaped}'")
    } else if shell.eq_ignore_ascii_case("powershell") {
        let escaped = raw.replace('\'', "''");
        format!("'{escaped}'")
    } else {
        let escaped = raw.replace('"', "\"\"");
        if escaped.contains(' ') {
            format!("\"{escaped}\"")
        } else {
            escaped
        }
    }
}

pub fn extract_tab_label_from_cwd(cwd: &str) -> String {
    let cleaned = cwd.trim().trim_end_matches(|c| c == '/' || c == '\\');
    if cleaned.is_empty() {
        return "SpecTerm".to_string();
    }
    if let Some(home) = home_dir() {
        let home_str = home.to_string_lossy();
        let home_clean = home_str.trim_end_matches(|c| c == '/' || c == '\\');
        if cleaned.eq_ignore_ascii_case(home_clean) {
            if let Some(leaf) = home.file_name() {
                return leaf.to_string_lossy().into_owned();
            }
            return "~".to_string();
        }
    }
    if cleaned.len() == 2 && cleaned.as_bytes()[1] == b':' {
        return format!("{}\\", cleaned);
    }
    cleaned
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("SpecTerm")
        .to_string()
}

// ── Win32 OS Utilities (Elevation, Clipboard, URL & File Openers) ──

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
    fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(h_mem: *mut c_void) -> i32;
    fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(
        process_handle: *mut c_void,
        desired_access: u32,
        token_handle: *mut *mut c_void,
    ) -> i32;
    fn GetTokenInformation(
        token_handle: *mut c_void,
        token_information_class: u32,
        token_information: *mut c_void,
        token_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(u_format: u32) -> *mut c_void;
    fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ELEVATION_CLASS: u32 = 20;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut elevation: u32 = 0;
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            &mut elevation as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elevation != 0
    }
}

pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let h_data = GetClipboardData(CF_UNICODETEXT);
        if h_data.is_null() {
            CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(h_data) as *const u16;
        let result = if !ptr.is_null() {
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = OsString::from_wide(slice).to_string_lossy().into_owned();
            GlobalUnlock(h_data);
            Some(s)
        } else {
            None
        };
        CloseClipboard();
        result
    }
}

pub fn set_clipboard_text(text: &str) -> bool {
    let wide: Vec<u16> = OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        EmptyClipboard();
        let h_mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if h_mem.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(h_mem) as *mut u16;
        if dst.is_null() {
            GlobalFree(h_mem);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        GlobalUnlock(h_mem);
        if SetClipboardData(CF_UNICODETEXT, h_mem).is_null() {
            GlobalFree(h_mem);
            CloseClipboard();
            return false;
        }
        CloseClipboard();
        true
    }
}

pub fn open_external_url(url: &str) -> Result<(), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Only http:// and https:// URLs are supported".into());
    }
    let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if res > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed ({res})"))
    }
}

fn resolve_file_candidate(raw_path: &str, cwd: Option<&str>) -> Option<PathBuf> {
    let trimmed = raw_path.trim().trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.len() >= 2
        && trimmed.as_bytes()[0] == b'/'
        && trimmed.as_bytes()[1].is_ascii_alphabetic()
        && (trimmed.len() == 2 || trimmed.as_bytes()[2] == b'/')
    {
        let drv = (trimmed.as_bytes()[1] as char).to_ascii_uppercase();
        let rest = if trimmed.len() > 2 {
            trimmed[2..].replace('/', "\\")
        } else {
            "\\".to_string()
        };
        PathBuf::from(format!("{drv}:{rest}"))
    } else {
        PathBuf::from(trimmed.replace('/', "\\"))
    };

    if normalized.is_absolute() {
        return normalized.is_file().then_some(normalized);
    }
    if let Some(base) = cwd {
        let base_path = PathBuf::from(base.replace('/', "\\"));
        let joined = base_path.join(&normalized);
        if joined.is_file() {
            return Some(joined);
        }
    }
    normalized.is_file().then_some(normalized)
}

fn find_editor_in_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for exe_name in ["code.cmd", "cursor.cmd", "code.exe", "cursor.exe"] {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn open_file_location(
    raw_path: &str,
    line: Option<u32>,
    col: Option<u32>,
    cwd: Option<&str>,
) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let resolved = resolve_file_candidate(raw_path, cwd)
        .ok_or_else(|| format!("File not found: {raw_path}"))?;

    if let Some(ln) = line {
        if let Some(editor) = find_editor_in_path() {
            let goto_arg = match col {
                Some(c) => format!("{}:{}:{}", resolved.display(), ln, c),
                None => format!("{}:{}", resolved.display(), ln),
            };
            let is_cmd = editor
                .extension()
                .map(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
                .unwrap_or(false);
            let spawned = if is_cmd {
                std::process::Command::new("cmd.exe")
                    .args(["/C", &editor.to_string_lossy(), "--goto", &goto_arg])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
            } else {
                std::process::Command::new(&editor)
                    .args(["--goto", &goto_arg])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
            };
            if spawned.is_ok() {
                return Ok(());
            }
        }
    }

    let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = resolved
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if res > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed ({res})"))
    }
}
