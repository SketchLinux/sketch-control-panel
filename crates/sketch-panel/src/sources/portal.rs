//! Opens files through the XDG desktop portal's file chooser, on the session bus.

use std::collections::HashMap;

use iced::futures::StreamExt;
use zbus::zvariant::{OwnedValue, Value};

use super::short_err;

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";

/// Largest file `pick` reads.
const MAX_BYTES: u64 = 64 * 1024;

/// Asks the user for one file matching `pattern` and returns its name and text,
/// or `None` when the user cancels.
pub async fn pick(
    title: &str,
    filter: &str,
    pattern: &str,
) -> Result<Option<(String, String)>, String> {
    let conn = zbus::Connection::session().await.map_err(short_err)?;
    let sender = conn
        .unique_name()
        .map(|n| n.trim_start_matches(':').replace('.', "_"))
        .ok_or("no session bus name")?;
    let token = format!("sketch{}", uuid::Uuid::new_v4().simple());
    let handle = format!("{DESKTOP_PATH}/request/{sender}/{token}");
    // Listen before the call, so a fast answer is not lost.
    let request = zbus::Proxy::new(&conn, DESKTOP, handle, "org.freedesktop.portal.Request")
        .await
        .map_err(short_err)?;
    let mut responses = request
        .receive_signal("Response")
        .await
        .map_err(short_err)?;
    let chooser = zbus::Proxy::new(
        &conn,
        DESKTOP,
        DESKTOP_PATH,
        "org.freedesktop.portal.FileChooser",
    )
    .await
    .map_err(short_err)?;
    let filters = vec![(filter, vec![(0u32, pattern)])];
    let options: HashMap<&str, Value<'_>> = HashMap::from([
        ("handle_token", Value::from(token.as_str())),
        ("modal", Value::from(true)),
        ("filters", Value::from(filters)),
    ]);
    chooser
        .call_method("OpenFile", &("", title, options))
        .await
        .map_err(short_err)?;
    let msg = responses.next().await.ok_or("the file chooser closed")?;
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        msg.body().deserialize().map_err(short_err)?;
    if code != 0 {
        return Ok(None);
    }
    let uri = results
        .get("uris")
        .and_then(|v| match &**v {
            Value::Array(a) => a.iter().find_map(|u| match u {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            }),
            _ => None,
        })
        .ok_or("the file chooser returned no file")?;
    let path = file_path(&uri).ok_or("the file is not a local file")?;
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let text = tokio::task::spawn_blocking(move || {
        let meta = std::fs::metadata(&path).map_err(short_err)?;
        if meta.len() > MAX_BYTES {
            return Err("the file is too large for a config".to_owned());
        }
        std::fs::read_to_string(&path).map_err(short_err)
    })
    .await
    .map_err(short_err)??;
    Ok(Some((name, text)))
}

/// `file:///run/media/a%20b.conf` → `/run/media/a b.conf`.
fn file_path(uri: &str) -> Option<String> {
    let raw = uri.strip_prefix("file://")?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = std::str::from_utf8(raw.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_uris_are_decoded() {
        assert_eq!(
            super::file_path("file:///run/media/usb/home%20router.conf").as_deref(),
            Some("/run/media/usb/home router.conf")
        );
        assert_eq!(super::file_path("https://example.net/x"), None);
    }
}
