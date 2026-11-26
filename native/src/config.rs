//! Persistent user configuration (`~/.config/specterm/config.json`),
//! CLI argument parsing (`specterm.exe <dir> --shell <profile> -e <cmd>`),
//! and optional Windows Explorer right-click integration (HKCU, zero UAC).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PROMPT_NAME_MAX_LEN: usize = 16;

/// Sanitizes a custom symbol-header username:
/// - Converts whitespace to `_`
/// - Keeps ONLY ASCII letters (`A-Z`, `a-z`), digits (`0-9`), and `_`
/// - Enforces max length of 16 characters so the prompt header never wraps or breaks UI
/// - Falls back to `"VECNA"` if empty
pub fn sanitize_prompt_name(raw: &str) -> String {
    let mut out = String::with_capacity(PROMPT_NAME_MAX_LEN);
    let mut prev_us = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            prev_us = false;
            Some(ch)
        } else if ch == '_' || ch.is_ascii_whitespace() {
            if prev_us || out.is_empty() {
                None
            } else {
                prev_us = true;
                Some('_')
            }
        } else {
            None
        };
        if let Some(c) = mapped {
            out.push(c);
            if out.len() >= PROMPT_NAME_MAX_LEN {
                break;
            }
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "VECNA".to_string()
    } else {
        out
    }
}

/// Returns the portable directory if SpecTerm is running in Portable Mode
/// (`portable.mode` marker or a local `config.json` sitting next to `specterm.exe`).
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if dir.join("portable.mode").is_file() || dir.join("config.json").is_file() {
        Some(dir.to_path_buf())
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpectreConfig {
    pub font_size: u32,
    pub glass_opacity: f64,
    pub scrollback: u32,
    pub default_shell: String,
    pub inherit_cwd: bool,
    pub confirm_close_busy_tab: bool,
    pub minimize_effect: String,
    pub prompt_name: String,
}

impl Default for SpectreConfig {
    fn default() -> Self {
        Self {
            font_size: 14,
            glass_opacity: 0.86,
            scrollback: 5_000,
            default_shell: "git-bash".to_string(),
            inherit_cwd: true,
            confirm_close_busy_tab: true,
            minimize_effect: "liquid-genie".to_string(),
            prompt_name: "VECNA".to_string(),
        }
    }
}

impl SpectreConfig {
    pub fn sanitize(&mut self) {
        self.font_size = self.font_size.clamp(10, 28);
        self.glass_opacity = (self.glass_opacity.clamp(0.45, 0.96) * 100.0).round() / 100.0;
        self.scrollback = self.scrollback.clamp(1_000, 100_000);
        if !matches!(
            self.default_shell.as_str(),
            "git-bash" | "powershell" | "cmd" | "wsl"
        ) {
            self.default_shell = "git-bash".to_string();
        }
        if !matches!(
            self.minimize_effect.as_str(),
            "liquid-genie"
                | "spectre-vortex"
                | "phantom-dissolve"
                | "origami-fold"
                | "prism-warp"
                | "curtain-slip"
                | "none"
        ) {
            self.minimize_effect = "liquid-genie".to_string();
        }
        self.prompt_name = sanitize_prompt_name(&self.prompt_name);
    }
}

pub fn config_file_path(home_dir: &Path) -> PathBuf {
    if let Some(pdir) = portable_dir() {
        return pdir.join("config.json");
    }
    home_dir
        .join(".config")
        .join("specterm")
        .join("config.json")
}

pub fn load_or_create_config(home_dir: &Path) -> SpectreConfig {
    let path = config_file_path(home_dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<SpectreConfig>(&raw) {
            cfg.sanitize();
            return cfg;
        }
    }
    // One-time graceful migration from earlier `~/.config/spectreterm/config.json` if present
    if portable_dir().is_none() {
        let legacy = home_dir
            .join(".config")
            .join("spectreterm")
            .join("config.json");
        if let Ok(raw) = std::fs::read_to_string(&legacy) {
            if let Ok(mut cfg) = serde_json::from_str::<SpectreConfig>(&raw) {
                cfg.sanitize();
                let _ = save_config(home_dir, &cfg);
                return cfg;
            }
        }
    }
    let cfg = SpectreConfig::default();
    let _ = save_config(home_dir, &cfg);
    cfg
}

pub fn save_config(home_dir: &Path, cfg: &SpectreConfig) -> Result<(), String> {
    let mut clean = cfg.clone();
    clean.sanitize();
    let path = config_file_path(home_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&path, &json).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchArgs {
    pub cwd: Option<String>,
    pub shell: Option<String>,
    pub exec_command: Option<String>,
    pub set_prompt_name: Option<String>,
    pub install_context_menu: bool,
    pub uninstall_context_menu: bool,
}

pub fn parse_launch_args() -> LaunchArgs {
    let mut out = LaunchArgs::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--cwd" | "-d" => {
                if let Some(val) = args.get(i + 1) {
                    out.cwd = Some(val.clone());
                    i += 1;
                }
            }
            "--shell" | "-s" => {
                if let Some(val) = args.get(i + 1) {
                    out.shell = Some(val.to_ascii_lowercase());
                    i += 1;
                }
            }
            "--exec" | "-e" => {
                if let Some(val) = args.get(i + 1) {
                    out.exec_command = Some(val.clone());
                    i += 1;
                }
            }
            "--set-prompt-name" => {
                if let Some(val) = args.get(i + 1) {
                    out.set_prompt_name = Some(val.clone());
                    i += 1;
                }
            }
            "--install-context-menu" => {
                out.install_context_menu = true;
            }
            "--uninstall-context-menu" => {
                out.uninstall_context_menu = true;
            }
            other if !other.starts_with('-') => {
                if out.cwd.is_none() && Path::new(other).is_dir() {
                    out.cwd = Some(other.to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Install or uninstall HKCU Windows Explorer right-click "Open in SpecTerm"
/// (requires zero admin / UAC elevation).
#[cfg(target_os = "windows")]
pub fn set_explorer_context_menu(install: bool) -> Result<(), String> {
    use std::process::Command;

    let keys = [
        r"HKCU\Software\Classes\Directory\Background\shell\SpecTerm",
        r"HKCU\Software\Classes\Directory\shell\SpecTerm",
    ];
    let legacy_keys = [
        r"HKCU\Software\Classes\Directory\Background\shell\SpectreTerm",
        r"HKCU\Software\Classes\Directory\shell\SpectreTerm",
    ];

    // Always clean up any legacy SpectreTerm key
    for k in legacy_keys {
        let _ = Command::new("reg").args(["delete", k, "/f"]).status();
    }

    if !install {
        for k in keys {
            let _ = Command::new("reg").args(["delete", k, "/f"]).status();
        }
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy();

    let entries = [
        (keys[0], format!("\"{exe_str}\" --cwd \"%V\"")),
        (keys[1], format!("\"{exe_str}\" --cwd \"%1\"")),
    ];

    for (base_key, cmd_val) in entries {
        let _ = Command::new("reg")
            .args(["add", base_key, "/ve", "/d", "Open in SpecTerm", "/f"])
            .status();
        let _ = Command::new("reg")
            .args(["add", base_key, "/v", "Icon", "/d", &exe_str, "/f"])
            .status();
        let cmd_key = format!(r"{base_key}\command");
        let st = Command::new("reg")
            .args(["add", &cmd_key, "/ve", "/d", &cmd_val, "/f"])
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err("Failed to register Explorer context menu".into());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn set_explorer_context_menu(_install: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::sanitize_prompt_name;

    #[test]
    fn prompt_name_sanitization_enforces_rules() {
        assert_eq!(sanitize_prompt_name("VECNA"), "VECNA");
        assert_eq!(sanitize_prompt_name("John Doe"), "John_Doe");
        assert_eq!(sanitize_prompt_name("  cyber   ghost  "), "cyber_ghost");
        assert_eq!(sanitize_prompt_name("user@123!#$%_ok"), "user123_ok");
        assert_eq!(
            sanitize_prompt_name("THIS_IS_A_SUPER_LONG_USERNAME_12345"),
            "THIS_IS_A_SUPER"
        );
        assert!(sanitize_prompt_name("THIS_IS_A_SUPER_LONG_USERNAME_12345").len() <= 16);
        assert_eq!(sanitize_prompt_name("   ___   "), "VECNA");
        assert_eq!(sanitize_prompt_name(""), "VECNA");
    }
}
