//! Native GTK file shelf: isolated GTK process, with native URI drag-and-drop.
use crate::{AppState, log, util};
use std::{io::{BufRead, BufReader, Write}, process::{Child, Command, Stdio}, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager};
// Missing cursor artwork is cosmetic; it does not mean a file transfer failed.
fn is_cursor_theme_notice(line: &str) -> bool {
    line.contains("Gdk-Message:")
        && line.contains("Unable to load dnd-")
        && line.contains("from the cursor theme")
}

static CHILD: Mutex<Option<Child>> = Mutex::new(None);

pub fn close() {
    if let Some(mut child) = CHILD.lock().unwrap().take() {
        // EOF also closes the host process when running through flatpak-spawn.
        drop(child.stdin.take());
        let _ = child.wait();
    }
}

#[tauri::command]
pub fn toggle_shelf(app: AppHandle) -> Result<(), String> {
    let mut slot = CHILD.lock().map_err(|e| e.to_string())?;
    if let Some(child) = slot.as_mut() {
        if child.try_wait().map_err(|e| e.to_string())?.is_none() {
            drop(child.stdin.take());
            let _ = child.wait();
            *slot = None;
            return Ok(());
        }
        *slot = None;
    }
    let mut cmd = if util::in_flatpak() {
        let mut c = Command::new("flatpak-spawn");
        c.args(["--host", "/usr/bin/python3"]);
        c
    } else { Command::new("/usr/bin/python3") };
    // The helper uses the host Python/GTK installation, not bundled AppImage
    // libraries or loader caches (which may be incompatible with PyGObject).
    crate::restart::clean_appimage_environment(&mut cmd);
    if std::env::var_os("APPIMAGE").is_some() {
        for name in ["GI_TYPELIB_PATH", "GTK_IM_MODULE_FILE", "GIO_EXTRA_MODULES", "GSETTINGS_SCHEMA_DIR", "GDK_BACKEND", "PYTHONHOME", "PYTHONPATH"] {
            cmd.env_remove(name);
        }
    }
    let settings = app.state::<AppState>().settings.get();
    let mut child = cmd.args(["-I", "-c", include_str!("../helpers/shelf.py")])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|e| format!("Cannot open screenshot shelf: {e}"))?;
    if let Err(e) = writeln!(child.stdin.as_mut().unwrap(), "{}", serde_json::to_string(&settings).unwrap()) {
        let _ = child.kill(); let _ = child.wait(); return Err(e.to_string());
    }
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let h = app.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) { log(&h, format!("Shelf: {line}")); }
    });
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            log(&app, format!("Shelf: {line}"));
            if !is_cursor_theme_notice(&line) {
                let _ = app.emit("shelf-error", line);
            }
        }
    });
    *slot = Some(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_cursor_theme_notice;

    #[test]
    fn cursor_warnings_are_not_transfer_errors() {
        assert!(is_cursor_theme_notice("Gdk-Message: 17:59:17.133: Unable to load dnd-none from the cursor theme"));
        assert!(is_cursor_theme_notice("Gdk-Message: 17:59:17.451: Unable to load dnd-copy from the cursor theme"));
        assert!(!is_cursor_theme_notice("Screenshot transfer failed: files are unavailable"));
        assert!(!is_cursor_theme_notice("Gdk-CRITICAL: display connection failed"));
        assert!(!is_cursor_theme_notice("Screenshot shelf: No desktop display available"));
    }
}
