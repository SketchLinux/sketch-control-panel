//! Follows the desktop's light/dark preference through the XDG desktop portal
//! (`org.freedesktop.appearance color-scheme`), which DMS and other shells set.

use iced::futures::{SinkExt, Stream, StreamExt};
use zbus::zvariant::{OwnedValue, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.Settings";
const NS: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// `true` when the desktop prefers dark. Emits the current value, then every change.
pub fn dark_mode() -> impl Stream<Item = bool> {
    iced::stream::channel(4, async |mut out| {
        let Ok(conn) = zbus::Connection::session().await else {
            return;
        };
        let Ok(proxy) = zbus::Proxy::new(&conn, DEST, PATH, IFACE).await else {
            return;
        };
        let initial = match proxy.call::<_, _, OwnedValue>("ReadOne", &(NS, KEY)).await {
            Ok(v) => Some(prefers_dark(&v)),
            // Older portals only have `Read`, which wraps the value once more.
            Err(_) => proxy
                .call::<_, _, OwnedValue>("Read", &(NS, KEY))
                .await
                .ok()
                .map(|v| prefers_dark(&v)),
        };
        if let Some(dark) = initial
            && out.send(dark).await.is_err()
        {
            return;
        }
        let Ok(mut changes) = proxy.receive_signal("SettingChanged").await else {
            return;
        };
        while let Some(msg) = changes.next().await {
            let Ok((ns, key, value)) = msg.body().deserialize::<(String, String, OwnedValue)>()
            else {
                continue;
            };
            if ns == NS && key == KEY && out.send(prefers_dark(&value)).await.is_err() {
                break;
            }
        }
    })
}

/// Portal values: 0 = no preference, 1 = prefer dark, 2 = prefer light.
fn prefers_dark(v: &Value<'_>) -> bool {
    match v {
        Value::U32(n) => *n == 1,
        Value::Value(inner) => prefers_dark(inner),
        _ => false,
    }
}
