//! Wayland virtual pointer (`zwlr_virtual_pointer_manager_v1`) and virtual
//! keyboard (`zwp_virtual_keyboard_manager_v1`) synthesis isolated behind an
//! asynchronous `tokio` actor channel so Wayland wire roundtrips never block
//! `tokio` worker threads.

use std::collections::HashSet;
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use nix::sys::memfd::{MFdFlags, memfd_create};
use sketch_core::{
    KeyboardActionKind, KeyboardActionRequest, MouseActionKind, MouseActionRequest,
    MouseButtonSpec, OutputInfo,
};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::timeout;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

use crate::capture::connect_wayland;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

const MOD_SHIFT: u32 = 0x01;
const MOD_CTRL: u32 = 0x04;
const MOD_ALT: u32 = 0x08;
const MOD_SUPER: u32 = 0x40;

const ACTOR_OP_TIMEOUT: Duration = Duration::from_secs(3);
const DYNAMIC_UNICODE_EVDEV_KEYCODE: u32 = 239;

/// `motion_absolute` units per logical pixel.
const POINTER_SUBPIXELS: u32 = 100;
/// Interval between motion events while the pointer glides.
const GLIDE_TICK: Duration = Duration::from_millis(4);
/// Fitts's law constants for the glide duration: `BASE + PER_BIT * log2(1 + distance / WIDTH)`.
const GLIDE_BASE: Duration = Duration::from_millis(80);
const GLIDE_PER_BIT: Duration = Duration::from_millis(70);
const GLIDE_TARGET_WIDTH: f64 = 24.0;

/// Duration of a glide across `distance` logical pixels.
///
/// The duration grows with the logarithm of the distance, so a move across a
/// 4K output stays below 0.6 seconds.
fn glide_duration(distance: f64) -> Duration {
    GLIDE_BASE + GLIDE_PER_BIT.mul_f64((1.0 + distance / GLIDE_TARGET_WIDTH).log2())
}

/// Fraction of the path covered at normalized time `tau` in `[0, 1]`.
///
/// This is the minimum-jerk profile: velocity and acceleration are zero at
/// both ends of the path.
fn glide_progress(tau: f64) -> f64 {
    let tau = tau.clamp(0.0, 1.0);
    tau * tau * tau * (10.0 + tau * (6.0 * tau - 15.0))
}

enum ActorOp {
    Reset,
    /// Moves the pointer to `target` (logical pixels) on an output of logical
    /// size `extent`. The pointer glides from `origin` when it is known.
    PointerMove {
        output_name: String,
        origin: Option<(f64, f64)>,
        target: (f64, f64),
        extent: (u32, u32),
    },
    PointerButton {
        output_name: String,
        btn_code: u32,
        pressed: bool,
    },
    PointerScroll {
        output_name: String,
        dx: f64,
        dy: f64,
    },
    KeyDown {
        unicode_slot: Option<char>,
        mods: u32,
        mod_keycodes: Vec<u32>,
        keycode: Option<u32>,
    },
    KeyUp {
        mods_were_set: bool,
        mod_keycodes: Vec<u32>,
        keycode: Option<u32>,
    },
}

struct ActorEnvelope {
    op: ActorOp,
    reply: oneshot::Sender<anyhow::Result<()>>,
}

struct OutputEntry {
    wl_output: wl_output::WlOutput,
    name: Option<String>,
}

struct InputWaylandApp {
    seat: Option<wl_seat::WlSeat>,
    outputs: Vec<OutputEntry>,
    ptr_mgr: Option<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1>,
    ptr_mgr_ver: u32,
    kbd_mgr: Option<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
}

struct LiveInputSession {
    conn: Connection,
    queue: EventQueue<InputWaylandApp>,
    qh: QueueHandle<InputWaylandApp>,
    app: InputWaylandApp,
    epoch: Instant,
    active_pointer: Option<(String, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1)>,
    held_buttons: HashSet<u32>,
    keyboard: Option<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1>,
    current_unicode_sym: Option<char>,
}

/// Async handle to Wayland virtual input devices backed by an isolated Wayland I/O worker.
pub struct WaylandInputHandle {
    tx: Mutex<Option<mpsc::UnboundedSender<ActorEnvelope>>>,
    /// Output name and logical position of the last synthesized motion.
    pointer: Mutex<Option<(String, (f64, f64))>>,
}

impl Default for WaylandInputHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl WaylandInputHandle {
    pub fn new() -> Self {
        Self {
            tx: Mutex::new(None),
            pointer: Mutex::new(None),
        }
    }

    async fn send_op(&self, op: ActorOp) -> anyhow::Result<()> {
        let sender = {
            let mut guard = self.tx.lock().await;
            match guard.as_ref().filter(|s| !s.is_closed()) {
                Some(existing) => existing.clone(),
                None => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    std::thread::Builder::new()
                        .name("sketch-wayland-input".into())
                        .spawn(move || run_input_actor(rx))
                        .context("cannot spawn Wayland input worker")?;
                    *guard = Some(tx.clone());
                    tx
                }
            }
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        sender
            .send(ActorEnvelope {
                op,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("Wayland input worker channel closed"))?;

        timeout(ACTOR_OP_TIMEOUT, reply_rx)
            .await
            .context("Wayland virtual input operation timed out")?
            .context("Wayland input worker dropped response")?
    }

    /// Releases any held buttons and destroys virtual devices on pause or stop.
    pub async fn reset(&self) {
        *self.pointer.lock().await = None;
        let is_spawned = self.tx.lock().await.is_some();
        if is_spawned {
            let _ = self.send_op(ActorOp::Reset).await;
        }
    }

    /// Logical position of the last synthesized motion on `output_name`.
    ///
    /// The position is not known before the first motion, after a reset, or
    /// when the last motion was on a different output.
    pub async fn pointer_position(&self, output_name: &str) -> Option<(f64, f64)> {
        self.pointer
            .lock()
            .await
            .as_ref()
            .filter(|(name, _)| name == output_name)
            .map(|(_, pos)| *pos)
    }

    async fn move_pointer(&self, output: &OutputInfo, target: (f64, f64)) -> anyhow::Result<()> {
        let origin = self.pointer_position(&output.name).await;
        // The position is not known if the motion fails part of the way.
        *self.pointer.lock().await = None;
        self.send_op(ActorOp::PointerMove {
            output_name: output.name.clone(),
            origin,
            target,
            extent: (output.logical_width, output.logical_height),
        })
        .await?;
        *self.pointer.lock().await = Some((output.name.clone(), target));
        Ok(())
    }

    pub async fn mouse_action(
        &self,
        req: &MouseActionRequest,
        output: &OutputInfo,
        start: Option<(f64, f64)>,
        end: Option<(f64, f64)>,
    ) -> anyhow::Result<String> {
        let btn_code = match req.button {
            MouseButtonSpec::Left => BTN_LEFT,
            MouseButtonSpec::Right => BTN_RIGHT,
            MouseButtonSpec::Middle => BTN_MIDDLE,
        };

        if let Some(target) = start {
            self.move_pointer(output, target).await?;
        }

        match req.action {
            MouseActionKind::Move => {
                let (sx, sy) = start.context("`move` requires `x` and `y`")?;
                Ok(format!(
                    "Moved pointer to ({sx:.1}, {sy:.1}) on `{}`",
                    output.name
                ))
            }
            MouseActionKind::Click => {
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: true,
                })
                .await?;
                tokio::time::sleep(Duration::from_millis(16)).await;
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: false,
                })
                .await?;
                Ok(format!("Clicked {:?} on `{}`", req.button, output.name))
            }
            MouseActionKind::DoubleClick => {
                for i in 0..2 {
                    if i > 0 {
                        tokio::time::sleep(Duration::from_millis(55)).await;
                    }
                    self.send_op(ActorOp::PointerButton {
                        output_name: output.name.clone(),
                        btn_code,
                        pressed: true,
                    })
                    .await?;
                    tokio::time::sleep(Duration::from_millis(16)).await;
                    self.send_op(ActorOp::PointerButton {
                        output_name: output.name.clone(),
                        btn_code,
                        pressed: false,
                    })
                    .await?;
                }
                Ok(format!(
                    "Double-clicked {:?} on `{}`",
                    req.button, output.name
                ))
            }
            MouseActionKind::Down => {
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: true,
                })
                .await?;
                Ok(format!("Pressed {:?} button down", req.button))
            }
            MouseActionKind::Up => {
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: false,
                })
                .await?;
                Ok(format!("Released {:?} button", req.button))
            }
            MouseActionKind::Drag => {
                let (sx, sy) = start.context("`drag` requires `x` and `y`")?;
                let (ex, ey) = end.context("`drag` requires `to_x` and `to_y`")?;
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: true,
                })
                .await?;
                tokio::time::sleep(Duration::from_millis(12)).await;
                self.move_pointer(output, (ex, ey)).await?;
                tokio::time::sleep(Duration::from_millis(12)).await;
                self.send_op(ActorOp::PointerButton {
                    output_name: output.name.clone(),
                    btn_code,
                    pressed: false,
                })
                .await?;
                Ok(format!(
                    "Dragged ({sx:.1}, {sy:.1}) -> ({ex:.1}, {ey:.1}) on `{}`",
                    output.name
                ))
            }
            MouseActionKind::Scroll => {
                let dx = req.dx.unwrap_or(0.0);
                let dy = req.dy.unwrap_or(0.0);
                self.send_op(ActorOp::PointerScroll {
                    output_name: output.name.clone(),
                    dx,
                    dy,
                })
                .await?;
                Ok(format!(
                    "Scrolled (dx={dx:.1}, dy={dy:.1}) on `{}`",
                    output.name
                ))
            }
        }
    }

    pub async fn keyboard_action(&self, req: &KeyboardActionRequest) -> anyhow::Result<String> {
        match req.action {
            KeyboardActionKind::TypeText => {
                let text = req.text.as_deref().context("`type_text` requires `text`")?;
                let mut count = 0_usize;
                for ch in text.chars() {
                    if let Some((evdev_code, shift)) = ascii_char_to_evdev(ch) {
                        let mods = if shift { MOD_SHIFT } else { 0 };
                        self.send_op(ActorOp::KeyDown {
                            unicode_slot: None,
                            mods,
                            mod_keycodes: Vec::new(),
                            keycode: Some(evdev_code),
                        })
                        .await?;
                        tokio::time::sleep(Duration::from_millis(4)).await;
                        self.send_op(ActorOp::KeyUp {
                            mods_were_set: mods != 0,
                            mod_keycodes: Vec::new(),
                            keycode: Some(evdev_code),
                        })
                        .await?;
                    } else if !ch.is_control() {
                        self.send_op(ActorOp::KeyDown {
                            unicode_slot: Some(ch),
                            mods: 0,
                            mod_keycodes: Vec::new(),
                            keycode: Some(DYNAMIC_UNICODE_EVDEV_KEYCODE),
                        })
                        .await?;
                        tokio::time::sleep(Duration::from_millis(4)).await;
                        self.send_op(ActorOp::KeyUp {
                            mods_were_set: false,
                            mod_keycodes: Vec::new(),
                            keycode: Some(DYNAMIC_UNICODE_EVDEV_KEYCODE),
                        })
                        .await?;
                    }
                    count += 1;
                }
                Ok(format!("Typed {count} character(s)"))
            }
            KeyboardActionKind::KeyCombo => {
                let combo = req
                    .keys
                    .as_deref()
                    .context("`key_combo` requires `keys` (e.g. `Ctrl+L` or `Return`)")?;
                let parsed = parse_key_combo(combo)?;
                self.send_op(ActorOp::KeyDown {
                    unicode_slot: None,
                    mods: parsed.mods,
                    mod_keycodes: parsed.mod_keycodes.clone(),
                    keycode: parsed.keycode,
                })
                .await?;
                tokio::time::sleep(Duration::from_millis(12)).await;
                self.send_op(ActorOp::KeyUp {
                    mods_were_set: parsed.mods != 0,
                    mod_keycodes: parsed.mod_keycodes,
                    keycode: parsed.keycode,
                })
                .await?;
                Ok(format!("Sent key combo `{combo}`"))
            }
        }
    }
}

fn run_input_actor(mut rx: mpsc::UnboundedReceiver<ActorEnvelope>) {
    let mut session: Option<LiveInputSession> = None;
    while let Some(env) = rx.blocking_recv() {
        let res = match env.op {
            ActorOp::Reset => {
                if let Some(mut s) = session.take() {
                    s.release_all();
                }
                Ok(())
            }
            other => (|| -> anyhow::Result<()> {
                let s = match session.as_mut() {
                    Some(existing) => existing,
                    None => session.insert(LiveInputSession::connect()?),
                };
                s.execute_op(other)
            })(),
        };
        let _ = env.reply.send(res);
    }
    if let Some(mut s) = session {
        s.release_all();
    }
}

impl LiveInputSession {
    fn connect() -> anyhow::Result<Self> {
        let conn = connect_wayland()?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut app = InputWaylandApp {
            seat: None,
            outputs: Vec::new(),
            ptr_mgr: None,
            ptr_mgr_ver: 0,
            kbd_mgr: None,
        };
        let _reg = conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut app)?;
        queue.roundtrip(&mut app)?;

        Ok(Self {
            conn,
            queue,
            qh,
            app,
            epoch: Instant::now(),
            active_pointer: None,
            held_buttons: HashSet::new(),
            keyboard: None,
            current_unicode_sym: None,
        })
    }

    fn now_ms(&self) -> u32 {
        (self.epoch.elapsed().as_millis() & 0xFFFF_FFFF) as u32
    }

    fn flush(&mut self) -> anyhow::Result<()> {
        self.conn.flush().context("Wayland flush failed")?;
        let _ = self.queue.dispatch_pending(&mut self.app);
        Ok(())
    }

    fn release_all(&mut self) {
        let t = self.now_ms();
        if let Some((_, ptr)) = self.active_pointer.take() {
            for btn in self.held_buttons.drain() {
                ptr.button(t, btn, wl_pointer::ButtonState::Released);
            }
            ptr.frame();
            ptr.destroy();
        }
        if let Some(kbd) = self.keyboard.take() {
            kbd.modifiers(0, 0, 0, 0);
            kbd.destroy();
        }
        let _ = self.conn.flush();
    }

    fn ensure_pointer(
        &mut self,
        output_name: &str,
    ) -> anyhow::Result<zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1> {
        if let Some((ref cur_out, ref ptr)) = self.active_pointer
            && cur_out == output_name
        {
            return Ok(ptr.clone());
        }
        if let Some((_, old)) = self.active_pointer.take() {
            old.destroy();
        }
        let mgr = self
            .app
            .ptr_mgr
            .as_ref()
            .context("compositor does not advertise `zwlr_virtual_pointer_manager_v1`")?;
        let seat = self.app.seat.as_ref();
        let wl_out = self
            .app
            .outputs
            .iter()
            .find(|o| o.name.as_deref() == Some(output_name))
            .map(|o| &o.wl_output);

        let ptr = if self.app.ptr_mgr_ver >= 2 && wl_out.is_some() {
            mgr.create_virtual_pointer_with_output(seat, wl_out, &self.qh, ())
        } else {
            mgr.create_virtual_pointer(seat, &self.qh, ())
        };
        self.active_pointer = Some((output_name.to_owned(), ptr.clone()));
        Ok(ptr)
    }

    /// Moves the pointer to `target` on `output_name`.
    ///
    /// When `origin` is known, the pointer glides from there along a straight
    /// line. The position on the line is a function of elapsed time, so late
    /// wakeups do not distort the speed. Otherwise the pointer jumps.
    fn move_pointer(
        &mut self,
        output_name: &str,
        origin: Option<(f64, f64)>,
        target: (f64, f64),
        extent: (u32, u32),
    ) -> anyhow::Result<()> {
        let ptr = self.ensure_pointer(output_name)?;

        if let Some(origin) = origin {
            let (dx, dy) = (target.0 - origin.0, target.1 - origin.1);
            let distance = dx.hypot(dy);
            if distance >= 1.0 {
                let duration = glide_duration(distance).as_secs_f64();
                let started = Instant::now();
                loop {
                    std::thread::sleep(GLIDE_TICK);
                    let tau = started.elapsed().as_secs_f64() / duration;
                    if tau >= 1.0 {
                        break;
                    }
                    let s = glide_progress(tau);
                    self.emit_motion(&ptr, (origin.0 + dx * s, origin.1 + dy * s), extent)?;
                }
            } else {
                // The compositor sends no motion event when the position does
                // not change, and some clients ignore a button press that no
                // motion came before. Move one pixel away and back.
                let step = if target.0 + 1.0 < f64::from(extent.0) {
                    1.0
                } else {
                    -1.0
                };
                self.emit_motion(&ptr, (target.0 + step, target.1), extent)?;
                std::thread::sleep(GLIDE_TICK);
            }
        }

        self.emit_motion(&ptr, target, extent)
    }

    fn emit_motion(
        &mut self,
        ptr: &zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
        pos: (f64, f64),
        extent: (u32, u32),
    ) -> anyhow::Result<()> {
        let ext_w = extent.0.max(1).saturating_mul(POINTER_SUBPIXELS);
        let ext_h = extent.1.max(1).saturating_mul(POINTER_SUBPIXELS);
        let scale = f64::from(POINTER_SUBPIXELS);
        let x_u = ((pos.0 * scale).round() as u32).min(ext_w - 1);
        let y_u = ((pos.1 * scale).round() as u32).min(ext_h - 1);
        ptr.motion_absolute(self.now_ms(), x_u, y_u, ext_w, ext_h);
        ptr.frame();
        self.flush()
    }

    fn ensure_keyboard(
        &mut self,
        unicode_extra: Option<char>,
    ) -> anyhow::Result<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1> {
        if let Some(ref existing) = self.keyboard
            && (unicode_extra.is_none() || self.current_unicode_sym == unicode_extra)
        {
            return Ok(existing.clone());
        }

        let kbd = match self.keyboard.clone() {
            Some(existing) => existing,
            None => {
                let mgr =
                    self.app.kbd_mgr.as_ref().context(
                        "compositor does not advertise `zwp_virtual_keyboard_manager_v1`",
                    )?;
                let seat = self
                    .app
                    .seat
                    .as_ref()
                    .context("compositor does not advertise `wl_seat`")?;
                let created = mgr.create_virtual_keyboard(seat, &self.qh, ());
                self.keyboard = Some(created.clone());
                created
            }
        };

        let mut buf = build_xkb_keymap(unicode_extra).into_bytes();
        buf.push(0);

        let mut fd = memfd_create("sketchctl-xkb-keymap", MFdFlags::MFD_CLOEXEC)?;
        std::fs::File::from(fd.try_clone()?).write_all(&buf)?;
        kbd.keymap(
            wl_keyboard::KeymapFormat::XkbV1.into(),
            fd.as_fd(),
            u32::try_from(buf.len())?,
        );
        self.current_unicode_sym = unicode_extra;
        self.flush()?;
        let _ = &mut fd;
        Ok(kbd)
    }

    fn execute_op(&mut self, op: ActorOp) -> anyhow::Result<()> {
        match op {
            ActorOp::Reset => {
                self.release_all();
                Ok(())
            }
            ActorOp::PointerMove {
                output_name,
                origin,
                target,
                extent,
            } => self.move_pointer(&output_name, origin, target, extent),
            ActorOp::PointerButton {
                output_name,
                btn_code,
                pressed,
            } => {
                let ptr = self.ensure_pointer(&output_name)?;
                if pressed {
                    self.held_buttons.insert(btn_code);
                    ptr.button(self.now_ms(), btn_code, wl_pointer::ButtonState::Pressed);
                } else {
                    self.held_buttons.remove(&btn_code);
                    ptr.button(self.now_ms(), btn_code, wl_pointer::ButtonState::Released);
                }
                ptr.frame();
                self.flush()
            }
            ActorOp::PointerScroll {
                output_name,
                dx,
                dy,
            } => {
                let ptr = self.ensure_pointer(&output_name)?;
                let t = self.now_ms();
                ptr.axis_source(wl_pointer::AxisSource::Wheel);
                if dy.abs() > f64::EPSILON {
                    ptr.axis(t, wl_pointer::Axis::VerticalScroll, dy * 15.0);
                }
                if dx.abs() > f64::EPSILON {
                    ptr.axis(t, wl_pointer::Axis::HorizontalScroll, dx * 15.0);
                }
                ptr.frame();
                self.flush()
            }
            ActorOp::KeyDown {
                unicode_slot,
                mods,
                mod_keycodes,
                keycode,
            } => {
                let kbd = self.ensure_keyboard(unicode_slot)?;
                if mods != 0 {
                    kbd.modifiers(mods, 0, 0, 0);
                }
                for mk in mod_keycodes {
                    kbd.key(self.now_ms(), mk, 1);
                }
                if let Some(kc) = keycode {
                    kbd.key(self.now_ms(), kc, 1);
                }
                self.flush()
            }
            ActorOp::KeyUp {
                mods_were_set,
                mod_keycodes,
                keycode,
            } => {
                if let Some(kbd) = self.keyboard.clone() {
                    if let Some(kc) = keycode {
                        kbd.key(self.now_ms(), kc, 0);
                    }
                    for mk in mod_keycodes.into_iter().rev() {
                        kbd.key(self.now_ms(), mk, 0);
                    }
                    if mods_were_set {
                        kbd.modifiers(0, 0, 0, 0);
                    }
                    self.flush()?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedCombo {
    pub mods: u32,
    pub mod_keycodes: Vec<u32>,
    pub keycode: Option<u32>,
}

/// Parses a key combination such as `"Ctrl+Shift+T"`, `"Alt+Tab"`, or `"Return"`.
pub fn parse_key_combo(combo: &str) -> anyhow::Result<ParsedCombo> {
    let mut mods = 0_u32;
    let mut mod_keycodes = Vec::new();
    let mut main_key: Option<u32> = None;

    for raw_part in combo.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw_part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" | "lctrl" => {
                mods |= MOD_CTRL;
                mod_keycodes.push(29);
            }
            "shift" | "lshift" => {
                mods |= MOD_SHIFT;
                mod_keycodes.push(42);
            }
            "alt" | "mod1" | "lalt" => {
                mods |= MOD_ALT;
                mod_keycodes.push(56);
            }
            "super" | "meta" | "win" | "mod" | "mod4" => {
                mods |= MOD_SUPER;
                mod_keycodes.push(125);
            }
            other => {
                let code = named_key_to_evdev(other)
                    .with_context(|| format!("unsupported key name `{raw_part}` in `{combo}`"))?;
                if main_key.is_some() {
                    bail!("multiple non-modifier keys in `{combo}`");
                }
                main_key = Some(code);
            }
        }
    }

    if main_key.is_none() && mod_keycodes.is_empty() {
        bail!("key combo `{combo}` is empty");
    }

    Ok(ParsedCombo {
        mods,
        mod_keycodes,
        keycode: main_key,
    })
}

fn named_key_to_evdev(name: &str) -> Option<u32> {
    if name.len() == 1 {
        let ch = name.chars().next()?;
        return ascii_char_to_evdev(ch.to_ascii_lowercase()).map(|(code, _)| code);
    }
    match name {
        "esc" | "escape" => Some(1),
        "backspace" => Some(14),
        "tab" => Some(15),
        "enter" | "return" => Some(28),
        "space" => Some(57),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        "home" => Some(102),
        "up" | "arrowup" => Some(103),
        "pageup" | "pgup" => Some(104),
        "left" | "arrowleft" => Some(105),
        "right" | "arrowright" => Some(106),
        "end" => Some(107),
        "down" | "arrowdown" => Some(108),
        "pagedown" | "pgdn" => Some(109),
        "insert" => Some(110),
        "delete" | "del" => Some(111),
        "minus" => Some(12),
        "equal" | "equals" => Some(13),
        "slash" => Some(53),
        _ => None,
    }
}

/// Maps a printable ASCII character to `(evdev_keycode, needs_shift)`.
pub fn ascii_char_to_evdev(ch: char) -> Option<(u32, bool)> {
    Some(match ch {
        '\n' | '\r' => (28, false),
        '\t' => (15, false),
        ' ' => (57, false),
        '`' => (41, false),
        '~' => (41, true),
        '1' => (2, false),
        '!' => (2, true),
        '2' => (3, false),
        '@' => (3, true),
        '3' => (4, false),
        '#' => (4, true),
        '4' => (5, false),
        '$' => (5, true),
        '5' => (6, false),
        '%' => (6, true),
        '6' => (7, false),
        '^' => (7, true),
        '7' => (8, false),
        '&' => (8, true),
        '8' => (9, false),
        '*' => (9, true),
        '9' => (10, false),
        '(' => (10, true),
        '0' => (11, false),
        ')' => (11, true),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        'q' => (16, false),
        'Q' => (16, true),
        'w' => (17, false),
        'W' => (17, true),
        'e' => (18, false),
        'E' => (18, true),
        'r' => (19, false),
        'R' => (19, true),
        't' => (20, false),
        'T' => (20, true),
        'y' => (21, false),
        'Y' => (21, true),
        'u' => (22, false),
        'U' => (22, true),
        'i' => (23, false),
        'I' => (23, true),
        'o' => (24, false),
        'O' => (24, true),
        'p' => (25, false),
        'P' => (25, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        'a' => (30, false),
        'A' => (30, true),
        's' => (31, false),
        'S' => (31, true),
        'd' => (32, false),
        'D' => (32, true),
        'f' => (33, false),
        'F' => (33, true),
        'g' => (34, false),
        'G' => (34, true),
        'h' => (35, false),
        'H' => (35, true),
        'j' => (36, false),
        'J' => (36, true),
        'k' => (37, false),
        'K' => (37, true),
        'l' => (38, false),
        'L' => (38, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '\\' => (43, false),
        '|' => (43, true),
        'z' => (44, false),
        'Z' => (44, true),
        'x' => (45, false),
        'X' => (45, true),
        'c' => (46, false),
        'C' => (46, true),
        'v' => (47, false),
        'V' => (47, true),
        'b' => (48, false),
        'B' => (48, true),
        'n' => (49, false),
        'N' => (49, true),
        'm' => (50, false),
        'M' => (50, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        _ => return None,
    })
}

/// Generates a standalone XKB v1 keymap covering US QWERTY, navigation, modifiers,
/// and an optional dynamic Unicode slot on `<I247>` (evdev 239).
pub fn build_xkb_keymap(unicode_slot: Option<char>) -> String {
    let uni_sym = match unicode_slot {
        Some(ch) => format!("U{:04X}", ch as u32),
        None => "NoSymbol".into(),
    };

    format!(
        r#"xkb_keymap {{
xkb_keycodes "sketch_evdev" {{
    minimum = 8;
    maximum = 255;
    <ESC> = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB> = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <RTSH> = 62; <LALT> = 64; <SPCE> = 65;
    <FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70; <FK05> = 71;
    <FK06> = 72; <FK07> = 73; <FK08> = 74; <FK09> = 75; <FK10> = 76;
    <FK11> = 95; <FK12> = 96;
    <HOME> = 110; <UP> = 111; <PGUP> = 112; <LEFT> = 113;
    <RGHT> = 114; <END> = 115; <DOWN> = 116; <PGDN> = 117;
    <INS> = 118; <DELE> = 119; <LWIN> = 133;
    <I247> = 247;
}};
xkb_types "minimal" {{
    virtual_modifiers Super;
    type "ONE_LEVEL" {{
        modifiers = none;
        level_name[Level1] = "Any";
    }};
    type "TWO_LEVEL" {{
        modifiers = Shift;
        map[Shift] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
    }};
}};
xkb_compatibility "minimal" {{
    interpret Any+AnyOf(all) {{ action = SetMods(modifiers=modMapMods); }};
}};
xkb_symbols "us_sketch" {{
    name[group1]="English (US)";
    key <ESC>  {{ [ Escape ] }};
    key <TLDE> {{ [ grave, asciitilde ] }};
    key <AE01> {{ [ 1, exclam ] }};
    key <AE02> {{ [ 2, at ] }};
    key <AE03> {{ [ 3, numbersign ] }};
    key <AE04> {{ [ 4, dollar ] }};
    key <AE05> {{ [ 5, percent ] }};
    key <AE06> {{ [ 6, asciicircum ] }};
    key <AE07> {{ [ 7, ampersand ] }};
    key <AE08> {{ [ 8, asterisk ] }};
    key <AE09> {{ [ 9, parenleft ] }};
    key <AE10> {{ [ 0, parenright ] }};
    key <AE11> {{ [ minus, underscore ] }};
    key <AE12> {{ [ equal, plus ] }};
    key <BKSP> {{ [ BackSpace ] }};
    key <TAB>  {{ [ Tab, ISO_Left_Tab ] }};
    key <AD01> {{ [ q, Q ] }};
    key <AD02> {{ [ w, W ] }};
    key <AD03> {{ [ e, E ] }};
    key <AD04> {{ [ r, R ] }};
    key <AD05> {{ [ t, T ] }};
    key <AD06> {{ [ y, Y ] }};
    key <AD07> {{ [ u, U ] }};
    key <AD08> {{ [ i, I ] }};
    key <AD09> {{ [ o, O ] }};
    key <AD10> {{ [ p, P ] }};
    key <AD11> {{ [ bracketleft, braceleft ] }};
    key <AD12> {{ [ bracketright, braceright ] }};
    key <RTRN> {{ [ Return ] }};
    key <LCTL> {{ [ Control_L ] }};
    key <AC01> {{ [ a, A ] }};
    key <AC02> {{ [ s, S ] }};
    key <AC03> {{ [ d, D ] }};
    key <AC04> {{ [ f, F ] }};
    key <AC05> {{ [ g, G ] }};
    key <AC06> {{ [ h, H ] }};
    key <AC07> {{ [ j, J ] }};
    key <AC08> {{ [ k, K ] }};
    key <AC09> {{ [ l, L ] }};
    key <AC10> {{ [ semicolon, colon ] }};
    key <AC11> {{ [ apostrophe, quotedbl ] }};
    key <LFSH> {{ [ Shift_L ] }};
    key <BKSL> {{ [ backslash, bar ] }};
    key <AB01> {{ [ z, Z ] }};
    key <AB02> {{ [ x, X ] }};
    key <AB03> {{ [ c, C ] }};
    key <AB04> {{ [ v, V ] }};
    key <AB05> {{ [ b, B ] }};
    key <AB06> {{ [ n, N ] }};
    key <AB07> {{ [ m, M ] }};
    key <AB08> {{ [ comma, less ] }};
    key <AB09> {{ [ period, greater ] }};
    key <AB10> {{ [ slash, question ] }};
    key <RTSH> {{ [ Shift_R ] }};
    key <LALT> {{ [ Alt_L ] }};
    key <SPCE> {{ [ space ] }};
    key <FK01> {{ [ F1 ] }}; key <FK02> {{ [ F2 ] }}; key <FK03> {{ [ F3 ] }};
    key <FK04> {{ [ F4 ] }}; key <FK05> {{ [ F5 ] }}; key <FK06> {{ [ F6 ] }};
    key <FK07> {{ [ F7 ] }}; key <FK08> {{ [ F8 ] }}; key <FK09> {{ [ F9 ] }};
    key <FK10> {{ [ F10 ] }}; key <FK11> {{ [ F11 ] }}; key <FK12> {{ [ F12 ] }};
    key <HOME> {{ [ Home ] }}; key <UP>   {{ [ Up ] }};   key <PGUP> {{ [ Prior ] }};
    key <LEFT> {{ [ Left ] }}; key <RGHT> {{ [ Right ] }}; key <END>  {{ [ End ] }};
    key <DOWN> {{ [ Down ] }}; key <PGDN> {{ [ Next ] }};  key <INS>  {{ [ Insert ] }};
    key <DELE> {{ [ Delete ] }};
    key <LWIN> {{ [ Super_L ] }};
    key <I247> {{ type[group1] = "ONE_LEVEL", [ {uni_sym} ] }};
    modifier_map Shift   {{ <LFSH>, <RTSH> }};
    modifier_map Control {{ <LCTL> }};
    modifier_map Mod1    {{ <LALT> }};
    modifier_map Mod4    {{ <LWIN> }};
}};
}};"#
    )
}

impl Dispatch<wl_registry::WlRegistry, ()> for InputWaylandApp {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" => {
                    if state.seat.is_none() {
                        state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                            name,
                            version.min(9),
                            qh,
                            (),
                        ));
                    }
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let wl_output =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, idx);
                    state.outputs.push(OutputEntry {
                        wl_output,
                        name: None,
                    });
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    let v = version.min(2);
                    state.ptr_mgr_ver = v;
                    state.ptr_mgr = Some(
                        registry
                            .bind::<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, _, _>(
                                name, v, qh, (),
                            ),
                    );
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.kbd_mgr = Some(
                        registry
                            .bind::<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ),
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for InputWaylandApp {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for InputWaylandApp {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(out) = state.outputs.get_mut(*idx)
        {
            out.name = Some(name);
        }
    }
}

impl Dispatch<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, ()>
    for InputWaylandApp
{
    fn event(
        _: &mut Self,
        _: &zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        _: zwlr_virtual_pointer_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1, ()> for InputWaylandApp {
    fn event(
        _: &mut Self,
        _: &zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
        _: zwlr_virtual_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, ()>
    for InputWaylandApp
{
    fn event(
        _: &mut Self,
        _: &zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        _: zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, ()> for InputWaylandApp {
    fn event(
        _: &mut Self,
        _: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        _: zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_combos_and_ascii_mappings() -> anyhow::Result<()> {
        let combo = parse_key_combo("Ctrl+Shift+T")?;
        assert_eq!(combo.mods, MOD_CTRL | MOD_SHIFT);
        assert_eq!(combo.keycode, Some(20));

        let ret = parse_key_combo("Return")?;
        assert_eq!(ret.mods, 0);
        assert_eq!(ret.keycode, Some(28));

        assert_eq!(ascii_char_to_evdev('A'), Some((30, true)));
        assert_eq!(ascii_char_to_evdev('-'), Some((12, false)));

        let km = build_xkb_keymap(Some('λ'));
        assert!(km.contains("U03BB"));
        Ok(())
    }

    #[test]
    fn glide_profile_is_monotonic_and_bounded() {
        assert_eq!(glide_progress(0.0), 0.0);
        assert_eq!(glide_progress(1.0), 1.0);
        assert!((glide_progress(0.5) - 0.5).abs() < 1e-12);
        let samples: Vec<f64> = (0..=100)
            .map(|i| glide_progress(f64::from(i) / 100.0))
            .collect();
        assert!(samples.windows(2).all(|w| w[0] <= w[1]));

        assert_eq!(glide_duration(0.0), GLIDE_BASE);
        assert!(glide_duration(100.0) < glide_duration(1000.0));
        // The diagonal of an 8K output must leave a wide margin below the actor timeout.
        assert!(glide_duration(8812.0) < ACTOR_OP_TIMEOUT / 3);
    }
}
