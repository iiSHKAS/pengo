//! Minimal client for xdg-desktop-portal "Request" calls: send the call, then wait for the
//! `org.freedesktop.portal.Request.Response` signal that carries the answer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::OwnedValue;
use zbus::MatchRule;

pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Sends the call made by `call` and returns the results of its Request.
///
/// `call` receives a fresh `handle_token`, which it must put into the method's options. The
/// signal subscription is created first, because the answer can arrive before the call returns.
/// On a timeout the waiting thread stays blocked until the caller closes `conn`.
pub fn request<F>(conn: &Connection, timeout: Duration, call: F) -> Result<HashMap<String, OwnedValue>, String>
where
    F: FnOnce(&str) -> zbus::Result<zbus::Message>,
{
    let sender = conn
        .unique_name()
        .ok_or("no D-Bus name")?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let token = format!("pengo_{}_{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .map_err(|e| e.to_string())?
        .member("Response")
        .map_err(|e| e.to_string())?
        .path(path.as_str())
        .map_err(|e| e.to_string())?
        .build();
    let mut replies = MessageIterator::for_match_rule(rule, conn, Some(1)).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(Ok(msg)) = replies.next() {
            let _ = tx.send(msg);
        }
    });
    call(&token).map_err(|e| e.to_string())?;
    let msg = rx.recv_timeout(timeout).map_err(|_| "the portal did not answer in time".to_string())?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(|e| e.to_string())?;
    match code {
        0 => Ok(results),
        1 => Err("the request was declined".into()),
        _ => Err("the portal could not complete the request".into()),
    }
}
