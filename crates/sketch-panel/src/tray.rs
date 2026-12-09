//! StatusNotifierItem tray icon (read by DMS and other SNI hosts).

use iced::futures::{SinkExt, Stream};
use iced::stream;
use ksni::TrayMethods;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    Open,
    Pause,
    Resume,
    Stop,
    ToggleMute,
    Quit,
}

struct NcuTray {
    tx: mpsc::UnboundedSender<TrayCmd>,
}

impl ksni::Tray for NcuTray {
    fn id(&self) -> String {
        sketch_core::APP_ID.into()
    }

    fn title(&self) -> String {
        "Sketch Control Panel".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![sheet_icon(32), sheet_icon(64)]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCmd::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let item = |label: &str, cmd: TrayCmd| -> ksni::MenuItem<Self> {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| {
                    let _ = t.tx.send(cmd);
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Open control panel", TrayCmd::Open),
            item("Pause session", TrayCmd::Pause),
            item("Resume session", TrayCmd::Resume),
            item("Stop session", TrayCmd::Stop),
            item("Mute / unmute voice", TrayCmd::ToggleMute),
            ksni::MenuItem::Separator,
            item("Quit", TrayCmd::Quit),
        ]
    }
}

/// Runs the tray for the life of the app and yields its commands.
pub fn commands() -> impl Stream<Item = TrayCmd> {
    stream::channel(16, async |mut out| {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = match (NcuTray { tx }).spawn().await {
            Ok(h) => Some(h),
            Err(err) => {
                tracing::warn!("tray icon unavailable: {err}");
                None
            }
        };
        while let Some(cmd) = rx.recv().await {
            if out.send(cmd).await.is_err() {
                break;
            }
        }
        drop(handle);
    })
}

/// A tiny drawing sheet: paper, double border, red title block (ARGB32, big-endian).
fn sheet_icon(n: i32) -> ksni::Icon {
    let paper = [0xFF, 0xEE, 0xF3, 0xF6];
    let ink = [0xFF, 0x1D, 0x35, 0x57];
    let red = [0xFF, 0xD1, 0x36, 0x1B];
    let clear = [0x00, 0x00, 0x00, 0x00];
    let u = n / 16;
    let mut data = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let edge = |m: i32, w: i32| {
                (x >= m && x < n - m && y >= m && y < n - m)
                    && (x < m + w || x >= n - m - w || y < m + w || y >= n - m - w)
            };
            let px = if x < u || x >= n - u || y < 2 * u || y >= n - 2 * u {
                clear
            } else if edge(u, u) || edge(3 * u, (u / 2).max(1)) {
                ink
            } else if x >= n - 8 * u && x < n - 3 * u && y >= n - 6 * u && y < n - 3 * u {
                red
            } else if x == 6 * u && y > 4 * u && y < n - 4 * u {
                ink
            } else {
                paper
            };
            data.extend_from_slice(&px);
        }
    }
    ksni::Icon {
        width: n,
        height: n,
        data,
    }
}
