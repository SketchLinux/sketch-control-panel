//! Material Design 3 Expressive "PAUSED" RGBA frame generator for the virtual camera.

use image::{Rgba, RgbaImage};

/// Renders a crisp Material 3 Expressive "SESSION PAUSED" frame at `width x height`.
pub fn render_paused_slate(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(320);
    let h = height.max(180);
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0x14, 0x12, 0x18, 0xFF])); // M3 surface

    // Centered M3 tonal container card (#211F26) with rounded corners (28px scaled).
    let card_w = (w * 56 / 100).clamp(280, 960);
    let card_h = (h * 38 / 100).clamp(150, 380);
    let cx = (w - card_w) / 2;
    let cy = (h - card_h) / 2;
    fill_rounded_rect(
        &mut img,
        cx,
        cy,
        card_w,
        card_h,
        28,
        Rgba([0x21, 0x1F, 0x26, 0xFF]),
    );

    // Primary container pill badge (#4F378B) near the top of the card.
    let pill_w = (card_w * 42 / 100).clamp(160, 360);
    let pill_h = (card_h * 22 / 100).clamp(36, 68);
    let px = cx + (card_w - pill_w) / 2;
    let py = cy + card_h / 5;
    fill_rounded_rect(
        &mut img,
        px,
        py,
        pill_w,
        pill_h,
        pill_h / 2,
        Rgba([0x4F, 0x37, 0x8B, 0xFF]),
    );

    // Pause icon bars (#D0BCFF) centered inside the pill badge.
    let bar_h = (pill_h * 48 / 100).max(12);
    let bar_w = (bar_h / 3).max(4);
    let gap = bar_w.max(4);
    let bx0 = px + (pill_w - (bar_w * 2 + gap)) / 2;
    let by0 = py + (pill_h - bar_h) / 2;
    fill_rounded_rect(
        &mut img,
        bx0,
        by0,
        bar_w,
        bar_h,
        2,
        Rgba([0xD0, 0xBC, 0xFF, 0xFF]),
    );
    fill_rounded_rect(
        &mut img,
        bx0 + bar_w + gap,
        by0,
        bar_w,
        bar_h,
        2,
        Rgba([0xD0, 0xBC, 0xFF, 0xFF]),
    );

    // Crisp 5x7 bitmap headline: "PAUSED" in M3 on-surface (#E6E0E9).
    let scale = (card_h / 36).clamp(3, 8);
    draw_banner_text(
        &mut img,
        "SESSION PAUSED",
        cx + card_w / 2,
        py + pill_h + card_h / 7,
        scale,
        Rgba([0xE6, 0xE0, 0xE9, 0xFF]),
    );

    // Subtitle accent bar (#938F99) beneath the headline.
    let sub_w = (card_w * 48 / 100).max(120);
    let sub_x = cx + (card_w - sub_w) / 2;
    let sub_y = cy + card_h - card_h / 5;
    fill_rounded_rect(
        &mut img,
        sub_x,
        sub_y,
        sub_w,
        6,
        3,
        Rgba([0x93, 0x8F, 0x99, 0xFF]),
    );

    img.into_raw()
}

fn fill_rounded_rect(
    img: &mut RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    radius: u32,
    color: Rgba<u8>,
) {
    let r = radius.min(w / 2).min(h / 2) as i64;
    let r2 = r * r;
    let max_x = (x + w).min(img.width());
    let max_y = (y + h).min(img.height());

    for py in y..max_y {
        for px in x..max_x {
            let lx = (px - x) as i64;
            let ly = (py - y) as i64;
            let dx = if lx < r {
                r - lx
            } else if lx >= (w as i64) - r {
                lx - ((w as i64) - r - 1)
            } else {
                0
            };
            let dy = if ly < r {
                r - ly
            } else if ly >= (h as i64) - r {
                ly - ((h as i64) - r - 1)
            } else {
                0
            };
            if dx * dx + dy * dy <= r2 {
                img.put_pixel(px, py, color);
            }
        }
    }
}

fn draw_banner_text(
    img: &mut RgbaImage,
    text: &str,
    center_x: u32,
    top_y: u32,
    scale: u32,
    color: Rgba<u8>,
) {
    let char_adv = 6 * scale;
    let total_w = (text.len() as u32)
        .saturating_mul(char_adv)
        .saturating_sub(scale);
    let start_x = center_x.saturating_sub(total_w / 2);

    for (idx, ch) in text.chars().enumerate() {
        let glyph = glyph_5x7(ch);
        let gx = start_x + (idx as u32) * char_adv;
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5_u32 {
                if (bits >> (4 - col)) & 1 == 1 {
                    let px0 = gx + col * scale;
                    let py0 = top_y + (row as u32) * scale;
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = px0 + sx;
                            let py = py0 + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, color);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        _ => [0; 7],
    }
}
