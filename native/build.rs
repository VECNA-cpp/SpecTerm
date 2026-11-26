use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../.spectre_rc");
    println!("cargo:rerun-if-changed=../conpty/conpty.dll");
    println!("cargo:rerun-if-changed=../conpty/OpenConsole.exe");
    println!("cargo:rerun-if-changed=icon.ico");
    println!("cargo:rerun-if-changed=fonts/FiraCode-Regular.ttf");
    println!("cargo:rerun-if-changed=fonts/Inter-Variable.ttf");
    println!("cargo:rerun-if-changed=fonts/NotoSansSymbols2-Regular.ttf");

    // Copy bundled Microsoft OpenConsole ConPTY next to compiled executable
    if let Ok(out_dir) = std::env::var("OUT_DIR") {
        let out_path = Path::new(&out_dir);
        if let Some(profile_dir) = out_path.ancestors().nth(3) {
            let src_dir = Path::new("../conpty");
            let dst_dir = profile_dir.join("conpty");
            if src_dir.is_dir() && std::fs::create_dir_all(&dst_dir).is_ok() {
                for name in ["conpty.dll", "OpenConsole.exe"] {
                    let src = src_dir.join(name);
                    let dst = dst_dir.join(name);
                    if src.is_file() {
                        let _ = std::fs::copy(src, dst);
                    }
                }
            }
        }
    }

    // Embed Windows application icon if MinGW windres is available
    let ico_path = Path::new("icon.ico");
    if ico_path.is_file() {
        if let Ok(out_dir) = std::env::var("OUT_DIR") {
            let rc_path = Path::new(&out_dir).join("spectre.rc");
            let res_path = Path::new(&out_dir).join("spectre.res");
            let abs_ico = std::fs::canonicalize(ico_path).unwrap_or_else(|_| ico_path.to_path_buf());
            let ico_escaped = abs_ico
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .replace('\\', "\\\\");
            let rc_content = format!(
                r#"1 ICON "{ico_escaped}"
1 VERSIONINFO
FILEVERSION 1,0,0,0
PRODUCTVERSION 1,0,0,0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "SpecTerm\0"
      VALUE "FileDescription", "SpecTerm\0"
      VALUE "FileVersion", "1.0.0.0\0"
      VALUE "InternalName", "specterm\0"
      VALUE "OriginalFilename", "specterm.exe\0"
      VALUE "ProductName", "SpecTerm\0"
      VALUE "ProductVersion", "1.0.0.0\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
            );
            if std::fs::write(&rc_path, rc_content).is_ok() {
                let status = std::process::Command::new("windres")
                    .args([
                        rc_path.to_string_lossy().as_ref(),
                        "-O",
                        "coff",
                        "-o",
                        res_path.to_string_lossy().as_ref(),
                    ])
                    .status();
                if matches!(status, Ok(s) if s.success()) {
                    println!("cargo:rustc-link-arg={}", res_path.display());
                }
            }
        }
    }
}
