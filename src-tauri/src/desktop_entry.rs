//! Desktop entry and icon for desktops that identify windows by application ID (KDE, Sway,
//! Hyprland...). The taskbar and the shortcuts portal look Pengo up as `pengo.desktop`; without
//! it the window gets the generic icon. `scripts/install.sh` writes a full entry; for every other
//! way of starting Pengo (cargo run, AppImage) this writes one pointing at the running program.
//! An entry that was not written by Pengo itself is never touched.

use std::path::{Path, PathBuf};

pub const APP_ID: &str = "pengo";
const MARKER: &str = "X-Pengo-Generated=true";
const ICON: &[u8] = include_bytes!("../icons/icon.png");

fn applications_dirs() -> Vec<PathBuf> {
    std::env::var_os("XDG_DATA_DIRS")
        .map(|v| std::env::split_paths(&v).collect::<Vec<_>>())
        .unwrap_or_else(|| vec!["/usr/local/share".into(), "/usr/share".into()])
        .into_iter()
        .chain(dirs::data_dir())
        .map(|d| d.join("applications"))
        .collect()
}

pub fn ensure() {
    let name = format!("{APP_ID}.desktop");
    let (Some(data), Ok(exe)) = (dirs::data_dir(), crate::launch_path::launch_path()) else { return };
    let ours = data.join("applications").join(&name);
    // Installed by the user, a package or install.sh: leave it alone.
    let foreign = applications_dirs().into_iter().map(|d| d.join(&name)).any(|p| {
        p.exists() && !(p == ours && std::fs::read_to_string(&p).is_ok_and(|c| c.contains(MARKER)))
    });
    if foreign {
        return;
    }
    let icon = data.join("icons/hicolor/512x512/apps").join(format!("{APP_ID}.png"));
    write_if_changed(&icon, ICON);
    let exe = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Pengo\nComment=Screenshot capture, library and editor\n\
         Exec=\"{exe}\"\nIcon={}\nCategories=Utility;Graphics;\nStartupWMClass={APP_ID}\nTerminal=false\n{MARKER}\n",
        icon.display()
    );
    write_if_changed(&ours, entry.as_bytes());
}

fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).is_ok_and(|c| c == bytes) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, bytes);
}
