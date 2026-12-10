//! Global shortcuts through `org.freedesktop.portal.GlobalShortcuts` (KDE Plasma, Hyprland,
//! COSMIC...). The compositor grabs the keys and tells us when one is pressed, so no keyboard
//! access is needed. GNOME keeps its own mechanism and never reaches this file.

use crate::portal;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

/// Name of Pengo's own desktop entry (`pengo.desktop`, see `desktop_entry`).
pub const APP_ID: &str = crate::desktop_entry::APP_ID;

struct Live {
    conn: Connection,
    session: String,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
static AVAILABLE: OnceLock<bool> = OnceLock::new();

/// True when the portal on this desktop implements GlobalShortcuts.
pub fn available() -> bool {
    *AVAILABLE.get_or_init(|| {
        let Ok(conn) = Connection::session() else { return false };
        conn.call_method(
            Some(portal::DESKTOP),
            portal::PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(IFACE, "version"),
        )
        .is_ok()
    })
}

/// "Ctrl+Shift+E" (Pengo's spelling) -> "CTRL+SHIFT+e" (the portal's XDG shortcut syntax).
fn trigger(accel: &str) -> Option<String> {
    let parts: Vec<&str> = accel.split('+').collect();
    let (mods, key) = parts.split_at(parts.len().checked_sub(1)?);
    let mut out = Vec::new();
    for m in mods {
        out.push(match *m {
            "Ctrl" => "CTRL",
            "Alt" => "ALT",
            "Shift" => "SHIFT",
            "Super" => "LOGO",
            _ => return None,
        }
        .to_string());
    }
    out.push(crate::linux_shortcuts::gtk_keysym(key.first()?)?);
    Some(out.join("+"))
}

fn description(action: &str) -> &'static str {
    match action {
        "region" => "Pengo: capture a region or window",
        "window" => "Pengo: capture the window under the pointer",
        "screen" => "Pengo: capture the screen under the pointer",
        "shelf" => "Pengo: screenshot shelf",
        _ => "Pengo",
    }
}

/// Opens a portal session and binds `bindings` (action -> accelerator). `on_activate` is called
/// with the action each time its key is pressed. Replaces any earlier session.
pub fn start(app_id: &str, bindings: &HashMap<String, String>, on_activate: impl Fn(String) + Send + 'static) -> Result<(), String> {
    stop();
    let conn = Connection::session().map_err(|e| e.to_string())?;
    let result = bind(&conn, app_id, bindings, on_activate);
    if result.is_err() {
        let _ = conn.close();
    }
    result
}

fn bind(conn: &Connection, app_id: &str, bindings: &HashMap<String, String>, on_activate: impl Fn(String) + Send + 'static) -> Result<(), String> {
    crate::desktop_entry::ensure();
    // Unsandboxed apps have no app id of their own; this tells the portal which one to use
    // (the entry in System Settings > Shortcuts). Older portals lack it: ignore failures.
    let _ = conn.call_method(
        Some("org.freedesktop.portal.Desktop"),
        portal::PATH,
        Some("org.freedesktop.host.portal.Registry"),
        "Register",
        &(app_id, HashMap::<&str, Value>::new()),
    );

    let created = portal::request(conn, Duration::from_secs(10), |token| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("handle_token", Value::from(token));
        options.insert("session_handle_token", Value::from(format!("{token}_session")));
        conn.call_method(Some(portal::DESKTOP), portal::PATH, Some(IFACE), "CreateSession", &(options,))
    })
    .map_err(|e| {
        if e.contains("app id is required") {
            "The desktop does not know Pengo's application ID. Install Pengo's desktop entry (scripts/install.sh) and start it from the application menu.".to_string()
        } else {
            e
        }
    })?;
    let session: String = created
        .get("session_handle")
        .and_then(|v| {
            let v = v.try_clone().ok()?;
            <String>::try_from(v.try_clone().ok()?).ok().or_else(|| <OwnedObjectPath>::try_from(v).ok().map(|p| p.to_string()))
        })
        .ok_or("the portal returned no session")?;

    let mut shortcuts: Vec<(String, HashMap<&str, Value>)> = Vec::new();
    for (action, accel) in bindings {
        let Some(preferred) = trigger(accel) else { continue };
        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("description", Value::from(description(action)));
        props.insert("preferred_trigger", Value::from(preferred));
        shortcuts.push((action.clone(), props));
    }
    let session_path = ObjectPath::try_from(session.as_str()).map_err(|e| e.to_string())?;
    portal::request(conn, Duration::from_secs(20), |token| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("handle_token", Value::from(token));
        conn.call_method(
            Some(portal::DESKTOP),
            portal::PATH,
            Some(IFACE),
            "BindShortcuts",
            &(&session_path, &shortcuts, "", options),
        )
    })?;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(IFACE)
        .map_err(|e| e.to_string())?
        .member("Activated")
        .map_err(|e| e.to_string())?
        .build();
    let events = MessageIterator::for_match_rule(rule, conn, Some(8)).map_err(|e| e.to_string())?;
    let mine = session.clone();
    std::thread::spawn(move || {
        // Ends when the connection is closed by `stop`.
        for msg in events.flatten() {
            let Ok((path, id, _time, _opts)) = msg.body().deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>() else { continue };
            if path.as_str() == mine {
                on_activate(id);
            }
        }
    });
    *LIVE.lock().unwrap() = Some(Live { conn: conn.clone(), session });
    Ok(())
}

pub fn stop() {
    let Some(live) = LIVE.lock().unwrap().take() else { return };
    let _ = live.conn.call_method(
        Some(portal::DESKTOP),
        live.session.as_str(),
        Some("org.freedesktop.portal.Session"),
        "Close",
        &(),
    );
    let _ = live.conn.close();
}

#[cfg(test)]
mod tests {
    use super::trigger;

    #[test]
    fn accelerators_become_portal_triggers() {
        assert_eq!(trigger("Ctrl+Shift+E").as_deref(), Some("CTRL+SHIFT+e"));
        assert_eq!(trigger("Ctrl+Alt+W").as_deref(), Some("CTRL+ALT+w"));
        assert_eq!(trigger("Ctrl+Shift+Space").as_deref(), Some("CTRL+SHIFT+space"));
        assert_eq!(trigger("Super+F5").as_deref(), Some("LOGO+F5"));
        assert_eq!(trigger("Hyper+E"), None);
    }
}
