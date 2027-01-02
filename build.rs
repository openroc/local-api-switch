// Embed the application icon into the executable.
//
// The icon is compiled by the Windows resource compiler (`rc.exe`) into a
// `.res` file which is then handed to the linker.  `rc.exe` ships with the
// Windows SDK; when it cannot be found the build simply continues without an
// icon, so the crate never depends on the SDK being installed.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe was not found; the executable is built without an icon");
        return;
    };
    let Ok(out_dir) = std::env::var("OUT_DIR") else { return };
    let out_dir = PathBuf::from(out_dir);

    // The icon path inside the .rc file needs escaped backslashes.
    let icon = PathBuf::from("assets").join("icon.ico");
    let icon_text = icon.to_string_lossy().replace('\\', "\\\\");
    let rc_file = out_dir.join("app_icon.rc");
    if std::fs::write(&rc_file, format!("1 ICON \"{icon_text}\"\n")).is_err() {
        return;
    }

    let res = out_dir.join("app_icon.res");
    let _ = std::fs::remove_file(&res);
    let status = Command::new(&rc)
        .arg("/fo")
        .arg(&res)
        .arg("/nologo")
        .arg(&rc_file)
        .status();
    match status {
        Ok(s) if s.success() && res.is_file() => {
            // Hand the compiled resources to the linker of the binary.
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe failed with status {s}; the executable is built without an icon");
        }
        Err(e) => {
            println!("cargo:warning=cannot run rc.exe ({e}); the executable is built without an icon");
        }
    }
}

/// Find the Windows resource compiler: first in `PATH`, then in the Windows
/// Kits directories (the newest version wins).
fn find_rc() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for root in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(version) = name.split('.').next().and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            let candidate = entry.path().join("x64").join("rc.exe");
            if candidate.is_file() {
                let better = match &best {
                    Some((v, _)) => version > *v,
                    None => true,
                };
                if better {
                    best = Some((version, candidate));
                }
            }
        }
    }
    best.map(|(_, path)| path)
}
