//! Wayland screen capture via `ext-image-copy-capture-v1`.

use std::io::Cursor;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use base64::Engine;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageEncoder, Rgba, RgbaImage};
use nix::sys::memfd::{MFdFlags, memfd_create};
use nix::sys::mman::{MapFlags, ProtFlags, mmap, munmap};
use nix::unistd::ftruncate;
use sketch_core::{CaptureMark, CaptureRequest, CaptureResponse, OutputInfo, Rect};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
    ext_image_copy_capture_session_v1,
};

/// Raw RGBA8 frame captured from a Wayland output.
pub struct CapturedFrame {
    pub output_name: String,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
struct BoundOutput {
    wl_output: wl_output::WlOutput,
    name: Option<String>,
    mode_width: u32,
    mode_height: u32,
    scale: i32,
}

/// State of one capture: the buffer constraints of its session, then the
/// result of its frame.
#[derive(Debug, Default)]
struct FrameCaptureState {
    formats: Vec<wl_shm::Format>,
    width: u32,
    height: u32,
    constraints_done: bool,
    ready: bool,
    failed: bool,
}

#[derive(Default)]
struct CaptureApp {
    outputs: Vec<BoundOutput>,
    shm: Option<wl_shm::WlShm>,
    sources:
        Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,
    manager: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
    frame: FrameCaptureState,
}

/// Persistent Wayland capture client reusable across frames (such as the virtual camera loop).
pub struct CaptureSession {
    _conn: Connection,
    event_queue: EventQueue<CaptureApp>,
    qh: QueueHandle<CaptureApp>,
    app: CaptureApp,
}

pub fn connect_wayland() -> anyhow::Result<Connection> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return Connection::connect_to_env().context("cannot connect to WAYLAND_DISPLAY");
    }
    let env = sketch_core::env::discover_desktop_env();
    let Some(display) = env.wayland_display else {
        bail!("WAYLAND_DISPLAY is not set and no wayland-* socket was found");
    };
    let sock_path: PathBuf = env.runtime_dir.join(display);
    let stream = std::os::unix::net::UnixStream::connect(&sock_path)
        .with_context(|| format!("cannot connect to Wayland socket {}", sock_path.display()))?;
    Connection::from_socket(stream).context("cannot initialize Wayland client connection")
}

impl CaptureSession {
    pub fn connect() -> anyhow::Result<Self> {
        let conn = connect_wayland()?;
        let mut event_queue = conn.new_event_queue();
        let qh = event_queue.handle();
        let mut app = CaptureApp::default();
        let _registry = conn.display().get_registry(&qh, ());
        // Roundtrip 1 discovers globals; roundtrip 2 receives initial wl_output events.
        event_queue
            .roundtrip(&mut app)
            .context("Wayland registry roundtrip failed")?;
        event_queue
            .roundtrip(&mut app)
            .context("Wayland output metadata roundtrip failed")?;

        if app.shm.is_none() {
            bail!("Wayland compositor does not advertise `wl_shm`");
        }
        if app.sources.is_none() {
            bail!(
                "Wayland compositor does not advertise `ext_output_image_capture_source_manager_v1`"
            );
        }
        if app.manager.is_none() {
            bail!("Wayland compositor does not advertise `ext_image_copy_capture_manager_v1`");
        }

        Ok(Self {
            _conn: conn,
            event_queue,
            qh,
            app,
        })
    }

    pub fn capture_rgba(
        &mut self,
        requested_output: Option<&str>,
        overlay_cursor: bool,
    ) -> anyhow::Result<CapturedFrame> {
        let target_idx = match requested_output {
            Some(name) => self
                .app
                .outputs
                .iter()
                .position(|o| o.name.as_deref() == Some(name))
                .with_context(|| format!("Wayland output `{name}` not found"))?,
            None => {
                if self.app.outputs.is_empty() {
                    bail!("Wayland compositor reported no `wl_output`");
                }
                0
            }
        };

        let wl_out = self.app.outputs[target_idx].wl_output.clone();
        let out_name = self.app.outputs[target_idx]
            .name
            .clone()
            .unwrap_or_else(|| format!("output-{target_idx}"));
        let out_scale = self.app.outputs[target_idx].scale.max(1);

        let sources = self
            .app
            .sources
            .as_ref()
            .context("capture source manager not initialized")?
            .clone();
        let manager = self
            .app
            .manager
            .as_ref()
            .context("capture manager not initialized")?
            .clone();
        let shm = self
            .app
            .shm
            .as_ref()
            .context("wl_shm not initialized")?
            .clone();

        // One session for each capture: the first frame of a session is
        // copied at once, and a later frame waits until the output changes.
        self.app.frame = FrameCaptureState::default();
        let options = if overlay_cursor {
            ext_image_copy_capture_manager_v1::Options::PaintCursors
        } else {
            ext_image_copy_capture_manager_v1::Options::empty()
        };
        let source = sources.create_source(&wl_out, &self.qh, ());
        let session = manager.create_session(&source, options, &self.qh, ());
        let result = self.capture_frame(&session, &shm, &out_name);
        session.destroy();
        source.destroy();
        let _ = self.event_queue.roundtrip(&mut self.app);
        let (width, height, rgba) = result?;

        Ok(CapturedFrame {
            output_name: out_name,
            width,
            height,
            scale: out_scale,
            rgba,
        })
    }

    /// Copies one frame of `session` into a new SHM buffer and returns its
    /// size and its pixels as RGBA8.
    fn capture_frame(
        &mut self,
        session: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        shm: &wl_shm::WlShm,
        out_name: &str,
    ) -> anyhow::Result<(u32, u32, Vec<u8>)> {
        while !self.app.frame.constraints_done && !self.app.frame.failed {
            self.event_queue
                .blocking_dispatch(&mut self.app)
                .context("Wayland dispatch failed while awaiting capture buffer info")?;
        }
        if self.app.frame.failed {
            bail!("compositor stopped the capture of `{out_name}` before buffer allocation");
        }

        let format = pick_shm_format(&self.app.frame.formats)
            .context("compositor offered no supported 32-bit SHM pixel format")?;
        let (width, height) = (self.app.frame.width, self.app.frame.height);
        let stride = width
            .checked_mul(4)
            .context("capture frame size overflow")?;
        let byte_len = (stride as usize)
            .checked_mul(height as usize)
            .context("capture frame size overflow")?;
        if byte_len == 0 {
            bail!("compositor reported zero-sized capture buffer");
        }

        let fd = create_shm_fd(byte_len)?;
        let pool = shm.create_pool(fd.as_fd(), i32::try_from(byte_len)?, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            i32::try_from(width)?,
            i32::try_from(height)?,
            i32::try_from(stride)?,
            format,
            &self.qh,
            (),
        );

        let frame = session.create_frame(&self.qh, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, i32::try_from(width)?, i32::try_from(height)?);
        frame.capture();

        let mut dispatch = Ok(());
        while dispatch.is_ok() && !self.app.frame.ready && !self.app.frame.failed {
            dispatch = self
                .event_queue
                .blocking_dispatch(&mut self.app)
                .map(drop)
                .context("Wayland dispatch failed while awaiting capture frame");
        }

        frame.destroy();
        buffer.destroy();
        pool.destroy();
        dispatch?;

        if self.app.frame.failed {
            bail!("compositor reported capture failure for `{out_name}`");
        }

        let rgba = read_shm_to_rgba(&fd, byte_len, format, width, height, stride)?;
        Ok((width, height, rgba))
    }
}

/// Upper limit for each of `delay_ms` and `settle_ms`.
pub const MAX_WAIT_MS: u32 = 10_000;

/// Interval between the frames compared during a `settle_ms` wait.
const SETTLE_INTERVAL: Duration = Duration::from_millis(120);
/// Distance in pixels between the samples compared in two frames.
const SETTLE_SAMPLE_STEP: usize = 4;
/// Largest channel difference for which a sample counts as unchanged.
const SETTLE_CHANNEL_TOLERANCE: u8 = 16;
/// Largest fraction of changed samples for which two frames count as equal.
const SETTLE_CHANGED_FRACTION: f64 = 0.002;
/// Largest fraction of changed samples that a background animation can cause.
/// Idle scenes of a 2D game change 2% to 3% of the samples in one interval,
/// and its short effects (a card that flies, a banner) change 4% to 9%.
const SETTLE_AMBIENT_FRACTION: f64 = 0.035;
/// Permitted ratio between the changed fractions of two consecutive intervals
/// for which the rate of change counts as steady.
const SETTLE_STEADY_RATIO: std::ops::RangeInclusive<f64> = 0.8..=1.25;
/// Number of consecutive calm intervals after which the screen counts as stable.
const SETTLE_CALM_INTERVALS: u32 = 2;

const MAX_MARKS: usize = 32;
const MARK_RADIUS: f64 = 9.0;
const POINTER_RADIUS: f64 = 14.0;
const MARK_COLOR: Rgba<u8> = Rgba([255, 0, 255, 255]);
const POINTER_COLOR: Rgba<u8> = Rgba([0, 255, 255, 255]);
const OUTLINE_COLOR: Rgba<u8> = Rgba([0, 0, 0, 255]);

/// 3x5 pixel digits. Each row uses 3 bits and the top row is in the high bits.
const DIGIT_GLYPHS: [u16; 10] = [
    0b111_101_101_101_111,
    0b010_110_010_010_111,
    0b111_001_111_100_111,
    0b111_001_111_001_111,
    0b101_101_111_001_001,
    0b111_100_111_001_111,
    0b111_100_111_101_111,
    0b111_001_001_001_001,
    0b111_101_111_101_111,
    0b111_101_111_001_111,
];
const DIGIT_COLS: i64 = 3;
const DIGIT_ROWS: i64 = 5;
const DIGIT_SCALE: i64 = 3;

/// Annotations drawn on a captured image, in logical output coordinates.
#[derive(Debug, Clone, Default)]
pub struct CaptureOverlay {
    pub marks: Vec<(f64, f64)>,
    pub pointer: Option<(f64, f64)>,
}

/// Rectangle in physical frame pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// Converts the requested logical region to frame pixels, limited to the frame.
fn region_to_pixels(
    region: Option<Rect>,
    logical: (u32, u32),
    physical: (u32, u32),
) -> anyhow::Result<PixelRect> {
    let full = PixelRect {
        x: 0,
        y: 0,
        width: physical.0,
        height: physical.1,
    };
    let Some(region) = region else {
        return Ok(full);
    };
    if ![region.x, region.y, region.width, region.height]
        .iter()
        .all(|v| v.is_finite())
    {
        bail!("`region` must contain finite numbers");
    }
    let sx = f64::from(physical.0) / f64::from(logical.0.max(1));
    let sy = f64::from(physical.1) / f64::from(logical.1.max(1));
    let x = ((region.x.max(0.0) * sx).floor() as u32).min(physical.0.saturating_sub(1));
    let y = ((region.y.max(0.0) * sy).floor() as u32).min(physical.1.saturating_sub(1));
    Ok(PixelRect {
        x,
        y,
        width: ((region.width * sx).round() as u32).clamp(1, physical.0 - x),
        height: ((region.height * sy).round() as u32).clamp(1, physical.1 - y),
    })
}

/// Fraction of the samples inside `area` that differ between `a` and `b`.
fn changed_fraction(a: &CapturedFrame, b: &CapturedFrame, area: PixelRect) -> f64 {
    if a.width != b.width || a.height != b.height {
        return 1.0;
    }
    let row_len = a.width as usize;
    let mut samples = 0_usize;
    let mut changed = 0_usize;
    for y in (area.y..area.y + area.height).step_by(SETTLE_SAMPLE_STEP) {
        for x in (area.x..area.x + area.width).step_by(SETTLE_SAMPLE_STEP) {
            let at = (y as usize * row_len + x as usize) * 4;
            samples += 1;
            if a.rgba[at..at + 3]
                .iter()
                .zip(&b.rgba[at..at + 3])
                .any(|(p, q)| p.abs_diff(*q) > SETTLE_CHANNEL_TOLERANCE)
            {
                changed += 1;
            }
        }
    }
    changed as f64 / samples.max(1) as f64
}

/// Returns `true` when almost all samples inside `area` have the same color.
///
/// A game shows such a frame between two scenes, so it is not a result.
fn is_uniform(frame: &CapturedFrame, area: PixelRect) -> bool {
    let row_len = frame.width as usize;
    let first = (area.y as usize * row_len + area.x as usize) * 4;
    let reference = &frame.rgba[first..first + 3];
    let mut samples = 0_usize;
    let mut different = 0_usize;
    for y in (area.y..area.y + area.height).step_by(SETTLE_SAMPLE_STEP) {
        for x in (area.x..area.x + area.width).step_by(SETTLE_SAMPLE_STEP) {
            let at = (y as usize * row_len + x as usize) * 4;
            samples += 1;
            if frame.rgba[at..at + 3]
                .iter()
                .zip(reference)
                .any(|(p, q)| p.abs_diff(*q) > SETTLE_CHANNEL_TOLERANCE)
            {
                different += 1;
            }
        }
    }
    different as f64 <= samples as f64 * SETTLE_CHANGED_FRACTION
}

/// Decides when the screen is stable from the changed fractions of
/// consecutive intervals.
///
/// An interval is calm when the screen does not change. It is also calm when
/// a small part changes at the same rate as in the interval before, which is
/// the mark of a background animation. A transition changes a large part, or
/// its rate rises and falls. The screen is stable after
/// [`SETTLE_CALM_INTERVALS`] calm intervals.
#[derive(Debug, Default)]
struct StabilityTracker {
    previous: Option<f64>,
    calm_intervals: u32,
}

impl StabilityTracker {
    fn observe(&mut self, current: f64) -> bool {
        let is_static = current <= SETTLE_CHANGED_FRACTION;
        let is_steady = current <= SETTLE_AMBIENT_FRACTION
            && self
                .previous
                .is_some_and(|p| p > 0.0 && SETTLE_STEADY_RATIO.contains(&(current / p)));
        self.calm_intervals = if is_static || is_steady {
            self.calm_intervals + 1
        } else {
            0
        };
        self.previous = Some(current);
        self.calm_intervals >= SETTLE_CALM_INTERVALS
    }
}

/// Replaces `frame` with newer frames until the screen is stable or `limit`
/// elapses. Returns whether the screen became stable, and the fraction of
/// the area that changed in the last interval.
fn wait_until_stable(
    session: &mut CaptureSession,
    frame: &mut CapturedFrame,
    area: PixelRect,
    limit: Duration,
) -> anyhow::Result<(bool, f64)> {
    let deadline = Instant::now() + limit;
    let output_name = frame.output_name.clone();
    let mut tracker = StabilityTracker::default();
    loop {
        std::thread::sleep(SETTLE_INTERVAL);
        let next = session.capture_rgba(Some(&output_name), true)?;
        let current = changed_fraction(frame, &next, area);
        *frame = next;
        if tracker.observe(current) && !is_uniform(frame, area) {
            return Ok((true, current));
        }
        if Instant::now() >= deadline {
            return Ok((false, current));
        }
    }
}

fn fill_rect(img: &mut RgbaImage, x: i64, y: i64, width: i64, height: i64, color: Rgba<u8>) {
    let x_end = (x + width).min(i64::from(img.width()));
    let y_end = (y + height).min(i64::from(img.height()));
    for py in y.max(0)..y_end {
        for px in x.max(0)..x_end {
            img.put_pixel(px as u32, py as u32, color);
        }
    }
}

/// Draws a ring with a dark outline, so that it is visible on any background.
fn draw_ring(img: &mut RgbaImage, center: (f64, f64), radius: f64, color: Rgba<u8>) {
    let reach = (radius + 3.0).ceil() as i64;
    let (cx, cy) = (center.0.round() as i64, center.1.round() as i64);
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let offset = (((dx * dx + dy * dy) as f64).sqrt() - radius).abs();
            if offset <= 1.0 {
                fill_rect(img, cx + dx, cy + dy, 1, 1, color);
            } else if offset <= 2.5 {
                fill_rect(img, cx + dx, cy + dy, 1, 1, OUTLINE_COLOR);
            }
        }
    }
}

/// Draws `number` on a dark box whose top-left corner is `origin`.
fn draw_number(img: &mut RgbaImage, origin: (i64, i64), number: u32, color: Rgba<u8>) {
    let text = number.to_string();
    let advance = (DIGIT_COLS + 1) * DIGIT_SCALE;
    let box_width = text.len() as i64 * advance + DIGIT_SCALE;
    let box_height = (DIGIT_ROWS + 2) * DIGIT_SCALE;
    fill_rect(
        img,
        origin.0,
        origin.1,
        box_width,
        box_height,
        OUTLINE_COLOR,
    );
    for (i, digit) in text.bytes().enumerate() {
        let glyph = DIGIT_GLYPHS[usize::from(digit - b'0')];
        for row in 0..DIGIT_ROWS {
            for col in 0..DIGIT_COLS {
                if glyph >> (DIGIT_ROWS * DIGIT_COLS - 1 - (row * DIGIT_COLS + col)) & 1 == 1 {
                    fill_rect(
                        img,
                        origin.0 + DIGIT_SCALE + i as i64 * advance + col * DIGIT_SCALE,
                        origin.1 + DIGIT_SCALE + row * DIGIT_SCALE,
                        DIGIT_SCALE,
                        DIGIT_SCALE,
                        color,
                    );
                }
            }
        }
    }
}

/// Captures a PNG screenshot and returns base64-encoded bytes with output geometry.
///
/// The function blocks for the `delay_ms` and `settle_ms` waits of `req`.
pub fn capture_screen_png(
    req: &CaptureRequest,
    target_output: Option<&str>,
    niri_meta: Option<&OutputInfo>,
    overlay: &CaptureOverlay,
) -> anyhow::Result<CaptureResponse> {
    let started = Instant::now();
    if let Some(delay) = req.delay_ms {
        std::thread::sleep(Duration::from_millis(u64::from(delay.min(MAX_WAIT_MS))));
    }

    let mut session = CaptureSession::connect()?;
    let mut frame = session.capture_rgba(target_output, true)?;

    let physical_width = frame.width;
    let physical_height = frame.height;
    let (logical_width, logical_height, scale) = match niri_meta {
        Some(meta) => (meta.logical_width, meta.logical_height, meta.scale),
        None => {
            let s = f64::from(frame.scale.max(1));
            (
                (f64::from(physical_width) / s).round().max(1.0) as u32,
                (f64::from(physical_height) / s).round().max(1.0) as u32,
                s,
            )
        }
    };

    let crop = region_to_pixels(
        req.region,
        (logical_width, logical_height),
        (physical_width, physical_height),
    )?;
    let settle = match req.settle_ms {
        Some(limit) if limit > 0 => Some(wait_until_stable(
            &mut session,
            &mut frame,
            crop,
            Duration::from_millis(u64::from(limit.min(MAX_WAIT_MS))),
        )?),
        _ => None,
    };
    let waited_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);

    // The region that the image shows, aligned to whole frame pixels.
    let logical_per_px_x = f64::from(logical_width) / f64::from(physical_width.max(1));
    let logical_per_px_y = f64::from(logical_height) / f64::from(physical_height.max(1));
    let region = Rect::new(
        f64::from(crop.x) * logical_per_px_x,
        f64::from(crop.y) * logical_per_px_y,
        f64::from(crop.width) * logical_per_px_x,
        f64::from(crop.height) * logical_per_px_y,
    );

    let desired_w = match req.max_width {
        Some(max_w) if max_w > 0 => max_w.min(crop.width),
        _ => (region.width.round() as u32).min(crop.width),
    }
    .max(1);

    let full = RgbaImage::from_raw(physical_width, physical_height, frame.rgba)
        .context("captured RGBA buffer size mismatch")?;
    let img = if (crop.width, crop.height) == (physical_width, physical_height) {
        full
    } else {
        image::imageops::crop_imm(&full, crop.x, crop.y, crop.width, crop.height).to_image()
    };

    let mut final_img = if desired_w != crop.width {
        let desired_h =
            ((u64::from(crop.height) * u64::from(desired_w)) / u64::from(crop.width)).max(1) as u32;
        DynamicImage::ImageRgba8(img)
            .resize_exact(desired_w, desired_h, FilterType::Triangle)
            .into_rgba8()
    } else {
        img
    };

    let image_width = final_img.width();
    let image_height = final_img.height();

    let to_image = |(lx, ly): (f64, f64)| {
        (
            (lx - region.x) * f64::from(image_width) / region.width,
            (ly - region.y) * f64::from(image_height) / region.height,
        )
    };
    if let Some(pointer) = overlay.pointer {
        draw_ring(
            &mut final_img,
            to_image(pointer),
            POINTER_RADIUS,
            POINTER_COLOR,
        );
    }
    let mut marks = Vec::new();
    for (index, &logical) in (1_u32..).zip(overlay.marks.iter().take(MAX_MARKS)) {
        let at = to_image(logical);
        draw_ring(&mut final_img, at, MARK_RADIUS, MARK_COLOR);
        let label_offset = MARK_RADIUS as i64 + 4;
        draw_number(
            &mut final_img,
            (
                at.0.round() as i64 + label_offset,
                at.1.round() as i64 - label_offset,
            ),
            index,
            MARK_COLOR,
        );
        marks.push(CaptureMark {
            index,
            logical: [logical.0, logical.1],
            image: [at.0, at.1],
        });
    }

    let mut png_bytes = Vec::with_capacity((image_width * image_height) as usize / 2);
    let encoder = PngEncoder::new(Cursor::new(&mut png_bytes));
    encoder
        .write_image(
            final_img.as_raw(),
            image_width,
            image_height,
            ColorType::Rgba8.into(),
        )
        .context("failed to encode PNG screenshot")?;

    let png_base64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);

    Ok(CaptureResponse {
        output: frame.output_name,
        mime_type: "image/png".into(),
        png_base64,
        image_width,
        image_height,
        logical_width,
        logical_height,
        physical_width,
        physical_height,
        scale,
        region: Some(region),
        settled: settle.map(|(stable, _)| stable),
        changed_fraction: settle.map(|(_, changed)| changed),
        waited_ms,
        marks,
        pointer: overlay.pointer.map(|(x, y)| [x, y]),
    })
}

fn pick_shm_format(offered: &[wl_shm::Format]) -> Option<wl_shm::Format> {
    [
        wl_shm::Format::Argb8888,
        wl_shm::Format::Xrgb8888,
        wl_shm::Format::Abgr8888,
        wl_shm::Format::Xbgr8888,
    ]
    .into_iter()
    .find(|wanted| offered.contains(wanted))
}

fn create_shm_fd(size: usize) -> anyhow::Result<OwnedFd> {
    let fd = memfd_create(
        "sketchctl-capture",
        MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
    )
    .context("memfd_create failed")?;
    ftruncate(&fd, i64::try_from(size)?).context("ftruncate on memfd failed")?;
    Ok(fd)
}

fn read_shm_to_rgba(
    fd: &OwnedFd,
    byte_len: usize,
    format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
) -> anyhow::Result<Vec<u8>> {
    let len_nz = std::num::NonZeroUsize::new(byte_len).context("empty SHM buffer")?;
    let ptr = unsafe {
        mmap(
            None,
            len_nz,
            ProtFlags::PROT_READ,
            MapFlags::MAP_SHARED,
            fd,
            0,
        )
        .context("mmap on capture memfd failed")?
    };

    let raw = unsafe { std::slice::from_raw_parts(ptr.as_ptr().cast::<u8>(), byte_len) };
    let mut out = vec![0_u8; (width as usize) * (height as usize) * 4];
    let row_bytes = (width as usize) * 4;

    for y in 0..(height as usize) {
        let src_start = y * (stride as usize);
        let src_row = &raw[src_start..src_start + row_bytes];
        let dst_start = y * row_bytes;
        let dst_row = &mut out[dst_start..dst_start + row_bytes];

        match format {
            wl_shm::Format::Argb8888 => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst_px = [src_px[2], src_px[1], src_px[0], src_px[3]];
                }
            }
            wl_shm::Format::Xrgb8888 => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst_px = [src_px[2], src_px[1], src_px[0], 0xFF];
                }
            }
            wl_shm::Format::Abgr8888 => {
                dst_row.copy_from_slice(src_row);
            }
            wl_shm::Format::Xbgr8888 => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst_px = [src_px[0], src_px[1], src_px[2], 0xFF];
                }
            }
            _ => {}
        }
    }

    unsafe {
        let _ = munmap(ptr, byte_len);
    }

    Ok(out)
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureApp {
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
                "wl_shm" => {
                    state.shm =
                        Some(registry.bind::<wl_shm::WlShm, _, _>(name, version.min(2), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let wl_output =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, idx);
                    state.outputs.push(BoundOutput {
                        wl_output,
                        name: None,
                        mode_width: 0,
                        mode_height: 0,
                        scale: 1,
                    });
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.sources = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for CaptureApp {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => out.name = Some(name),
            wl_output::Event::Mode { width, height, .. } => {
                out.mode_width = width.max(0) as u32;
                out.mode_height = height.max(0) as u32;
            }
            wl_output::Event::Scale { factor } => out.scale = factor.max(1),
            _ => {}
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for CaptureApp {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for CaptureApp {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for CaptureApp {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Objects that send no event the capture needs.
macro_rules! ignore_events {
    ($($interface:ty),+ $(,)?) => {$(
        impl Dispatch<$interface, ()> for CaptureApp {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )+};
}

ignore_events!(
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
);

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()> for CaptureApp {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => {
                state.frame.width = width;
                state.frame.height = height;
            }
            Event::ShmFormat {
                format: WEnum::Value(format),
            } => state.frame.formats.push(format),
            Event::Done => state.frame.constraints_done = true,
            Event::Stopped => state.frame.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ()> for CaptureApp {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.frame.ready = true,
            Event::Failed { .. } => state.frame.failed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_capture_produces_valid_png_when_wayland_present() -> anyhow::Result<()> {
        let env = sketch_core::env::discover_desktop_env();
        if env.wayland_display.is_none() {
            return Ok(());
        }
        let resp = capture_screen_png(
            &CaptureRequest {
                max_width: Some(640),
                ..CaptureRequest::default()
            },
            None,
            None,
            &CaptureOverlay::default(),
        )?;

        assert_eq!(resp.mime_type, "image/png");
        assert!(resp.image_width > 0 && resp.image_width <= 640);
        assert!(resp.image_height > 0);
        let decoded = base64::engine::general_purpose::STANDARD.decode(&resp.png_base64)?;
        assert!(decoded.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        Ok(())
    }

    fn solid_frame(width: u32, height: u32, value: u8) -> CapturedFrame {
        CapturedFrame {
            output_name: "test".into(),
            width,
            height,
            scale: 1,
            rgba: vec![value; (width * height * 4) as usize],
        }
    }

    #[test]
    fn region_maps_to_frame_pixels_and_stays_inside_the_frame() -> anyhow::Result<()> {
        let logical = (2560, 1440);
        let physical = (3840, 2160);
        let inside = region_to_pixels(
            Some(Rect::new(100.0, 200.0, 400.0, 300.0)),
            logical,
            physical,
        )?;
        assert_eq!(
            inside,
            PixelRect {
                x: 150,
                y: 300,
                width: 600,
                height: 450
            }
        );
        let outside = region_to_pixels(
            Some(Rect::new(2500.0, 1400.0, 400.0, 300.0)),
            logical,
            physical,
        )?;
        assert_eq!(
            (outside.x + outside.width, outside.y + outside.height),
            physical
        );
        assert!(
            region_to_pixels(Some(Rect::new(f64::NAN, 0.0, 1.0, 1.0)), logical, physical).is_err()
        );
        Ok(())
    }

    #[test]
    fn changed_fraction_ignores_changes_outside_the_area() {
        let a = solid_frame(64, 64, 0);
        let mut b = solid_frame(64, 64, 0);
        let left = PixelRect {
            x: 0,
            y: 0,
            width: 32,
            height: 64,
        };
        let right = PixelRect { x: 32, ..left };
        // Change the right half of `b`.
        for row in b.rgba.as_chunks_mut::<{ 64 * 4 }>().0 {
            row[32 * 4..].fill(200);
        }
        assert_eq!(changed_fraction(&a, &b, left), 0.0);
        assert_eq!(changed_fraction(&a, &b, right), 1.0);
    }

    fn stable_after(fractions: &[f64]) -> Option<usize> {
        let mut tracker = StabilityTracker::default();
        fractions.iter().position(|&f| tracker.observe(f))
    }

    #[test]
    fn stable_screen_is_static_or_changes_at_a_steady_low_rate() {
        assert_eq!(stable_after(&[0.0, 0.0]), Some(1));
        // Background animation: small and steady.
        assert_eq!(stable_after(&[0.025, 0.026, 0.024]), Some(2));
        // A short effect changes a larger part at a steady rate.
        assert_eq!(stable_after(&[0.06, 0.06, 0.06, 0.06]), None);
        // Fade: all samples change.
        assert_eq!(stable_after(&[1.0, 1.0, 1.0, 1.0]), None);
        // A transition, then a static screen.
        assert_eq!(stable_after(&[0.6, 0.3, 0.04, 0.0, 0.0]), Some(4));
        // A change of rate starts the count again.
        assert_eq!(stable_after(&[0.03, 0.03, 0.09, 0.03, 0.03, 0.03]), Some(5));
    }

    #[test]
    fn uniform_frame_is_detected_inside_the_area() {
        let mut frame = solid_frame(64, 64, 0);
        let whole = PixelRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        };
        assert!(is_uniform(&frame, whole));
        for row in frame.rgba.as_chunks_mut::<{ 64 * 4 }>().0 {
            row[32 * 4..].fill(200);
        }
        assert!(!is_uniform(&frame, whole));
        assert!(is_uniform(&frame, PixelRect { width: 32, ..whole }));
    }

    #[test]
    fn ring_and_number_stay_inside_the_image() {
        let mut img = RgbaImage::new(40, 40);
        draw_ring(&mut img, (0.0, 39.0), MARK_RADIUS, MARK_COLOR);
        draw_number(&mut img, (30, -5), 12, MARK_COLOR);
        assert!(img.pixels().any(|p| *p == MARK_COLOR));
    }
}
