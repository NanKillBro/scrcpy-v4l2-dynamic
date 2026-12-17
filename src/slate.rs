use crate::config::UiConfig;
use image::imageops::FilterType;
use log::warn;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlateKind {
    Standby,
    Connecting,
    Switching,
    Disconnected,
    Error,
}

impl SlateKind {
    fn accent_rgb(self) -> (u8, u8, u8) {
        match self {
            SlateKind::Standby => (110, 122, 145),
            SlateKind::Connecting => (245, 178, 66),
            SlateKind::Switching => (90, 169, 250),
            SlateKind::Disconnected => (235, 95, 95),
            SlateKind::Error => (235, 78, 110),
        }
    }

    fn default_title(self) -> &'static str {
        match self {
            SlateKind::Standby => "CAMERA STANDBY",
            SlateKind::Connecting => "CONNECTING TO PHONE...",
            SlateKind::Switching => "SWITCHING CAMERA...",
            SlateKind::Disconnected => "PHONE DISCONNECTED",
            SlateKind::Error => "CAMERA ERROR",
        }
    }
}

pub struct SlateRenderer {
    width: u32,
    height: u32,
    custom_cache: HashMap<SlateKind, Vec<u8>>,
}

impl SlateRenderer {
    pub fn new(width: u32, height: u32, ui: &UiConfig) -> Self {
        let mut custom_cache = HashMap::new();
        let pairs = [
            (SlateKind::Standby, ui.standby_image.as_deref()),
            (SlateKind::Connecting, ui.connecting_image.as_deref()),
            (SlateKind::Switching, ui.switching_image.as_deref()),
            (SlateKind::Disconnected, ui.disconnected_image.as_deref()),
            (SlateKind::Error, ui.error_image.as_deref()),
        ];
        for (kind, maybe_path) in pairs {
            if let Some(p) = maybe_path.filter(|s| !s.trim().is_empty()) {
                match load_image_as_yuv420p(Path::new(p), width, height) {
                    Ok(buf) => {
                        custom_cache.insert(kind, buf);
                    }
                    Err(err) => {
                        warn!("Failed to load custom {kind:?} slate image '{p}': {err}; using built-in slate");
                    }
                }
            }
        }
        Self {
            width,
            height,
            custom_cache,
        }
    }

    pub fn render(&self, kind: SlateKind, subtitle: &str) -> Vec<u8> {
        if let Some(cached) = self.custom_cache.get(&kind) {
            return cached.clone();
        }
        render_builtin_slate(self.width, self.height, kind, subtitle)
    }
}

fn load_image_as_yuv420p(path: &Path, width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let img = image::open(path)?;
    let resized = img.resize_to_fill(width, height, FilterType::Triangle).to_rgb8();
    Ok(rgb_to_yuv420p(resized.as_raw(), width as usize, height as usize))
}

fn render_builtin_slate(width: u32, height: u32, kind: SlateKind, subtitle: &str) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut rgb = vec![0u8; w * h * 3];

    // Subtle vertical charcoal gradient background
    for y in 0..h {
        let t = (y as f32) / (h.max(1) as f32);
        let r = (18.0 + t * 8.0) as u8;
        let g = (20.0 + t * 9.0) as u8;
        let b = (27.0 + t * 12.0) as u8;
        let row = y * w * 3;
        for x in 0..w {
            let idx = row + x * 3;
            rgb[idx] = r;
            rgb[idx + 1] = g;
            rgb[idx + 2] = b;
        }
    }

    let accent = kind.accent_rgb();
    let cx = (w / 2) as i32;
    let cy = (h as i32 * 40) / 100;
    let radius = ((w.min(h) as i32) * 8) / 100;
    let ring_thick = (radius / 6).max(3);

    // Draw minimalist camera badge ring + center status dot
    draw_ring(&mut rgb, w, h, cx, cy, radius, ring_thick, accent);
    draw_filled_circle(&mut rgb, w, h, cx, cy, (radius * 38) / 100, accent);

    // Subtle horizontal divider pill below badge
    let bar_w = (w / 6).max(80) as i32;
    let bar_y = cy + radius + (h as i32 * 5 / 100);
    fill_rect(&mut rgb, w, h, cx - bar_w / 2, bar_y, bar_w, 3, accent);

    // Title text
    let title = kind.default_title();
    let title_scale = ((h / 180).max(2).min(6)) as usize;
    let title_y = (bar_y + (h as i32 * 4 / 100)).max(0) as usize;
    draw_text_centered(&mut rgb, w, h, title, title_y, title_scale, (238, 241, 246));

    // Subtitle text
    if !subtitle.is_empty() {
        let sub_scale = ((title_scale * 2) / 3).max(2);
        let sub_y = title_y + 7 * title_scale + (h / 24).max(12);
        draw_text_centered(&mut rgb, w, h, subtitle, sub_y, sub_scale, (154, 164, 182));
    }

    // Footer brand tag
    let foot_scale = (h / 360).max(1).min(2);
    let foot_y = h.saturating_sub(7 * foot_scale + (h / 20).max(14));
    draw_text_centered(
        &mut rgb,
        w,
        h,
        "SCRCPY-V4L2-DYNAMIC",
        foot_y,
        foot_scale,
        (86, 95, 114),
    );

    rgb_to_yuv420p(&rgb, w, h)
}

fn set_px(rgb: &mut [u8], w: usize, h: usize, x: i32, y: i32, color: (u8, u8, u8)) {
    if x < 0 || y < 0 || (x as usize) >= w || (y as usize) >= h {
        return;
    }
    let idx = ((y as usize) * w + (x as usize)) * 3;
    rgb[idx] = color.0;
    rgb[idx + 1] = color.1;
    rgb[idx + 2] = color.2;
}

fn fill_rect(rgb: &mut [u8], w: usize, h: usize, x: i32, y: i32, rw: i32, rh: i32, c: (u8, u8, u8)) {
    for dy in 0..rh {
        for dx in 0..rw {
            set_px(rgb, w, h, x + dx, y + dy, c);
        }
    }
}

fn draw_ring(
    rgb: &mut [u8],
    w: usize,
    h: usize,
    cx: i32,
    cy: i32,
    r: i32,
    thick: i32,
    c: (u8, u8, u8),
) {
    let r_out2 = (r * r) as i64;
    let r_in = (r - thick).max(0);
    let r_in2 = (r_in * r_in) as i64;
    for dy in -r..=r {
        for dx in -r..=r {
            let d2 = (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64);
            if d2 <= r_out2 && d2 >= r_in2 {
                set_px(rgb, w, h, cx + dx, cy + dy, c);
            }
        }
    }
}

fn draw_filled_circle(
    rgb: &mut [u8],
    w: usize,
    h: usize,
    cx: i32,
    cy: i32,
    r: i32,
    c: (u8, u8, u8),
) {
    let r2 = (r * r) as i64;
    for dy in -r..=r {
        for dx in -r..=r {
            let d2 = (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64);
            if d2 <= r2 {
                set_px(rgb, w, h, cx + dx, cy + dy, c);
            }
        }
    }
}

fn draw_text_centered(
    rgb: &mut [u8],
    w: usize,
    h: usize,
    text: &str,
    y: usize,
    scale: usize,
    color: (u8, u8, u8),
) {
    let chars: Vec<char> = text.chars().take(64).collect();
    if chars.is_empty() {
        return;
    }
    let glyph_adv = 6 * scale;
    let total_w = chars.len() * glyph_adv - scale;
    let start_x = w.saturating_sub(total_w) / 2;

    for (i, ch) in chars.iter().enumerate() {
        let gx = start_x + i * glyph_adv;
        let bitmap = glyph_5x7(ch.to_ascii_uppercase());
        for (row, bits) in bitmap.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 != 0 {
                    fill_rect(
                        rgb,
                        w,
                        h,
                        (gx + col * scale) as i32,
                        (y + row * scale) as i32,
                        scale as i32,
                        scale as i32,
                        color,
                    );
                }
            }
        }
    }
}

/// Converts packed RGB24 into planar YUV420P (BT.709 limited range).
pub fn rgb_to_yuv420p(rgb: &[u8], w: usize, h: usize) -> Vec<u8> {
    let y_len = w * h;
    let uv_len = (w / 2) * (h / 2);
    let mut out = vec![0u8; y_len + uv_len * 2];
    let (y_plane, uv_planes) = out.split_at_mut(y_len);
    let (u_plane, v_plane) = uv_planes.split_at_mut(uv_len);

    for py in 0..h {
        let row_off = py * w;
        for px in 0..w {
            let idx = (row_off + px) * 3;
            let r = rgb[idx] as i32;
            let g = rgb[idx + 1] as i32;
            let b = rgb[idx + 2] as i32;
            let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
            y_plane[row_off + px] = y.clamp(16, 235) as u8;
        }
    }

    let cw = w / 2;
    for by in 0..(h / 2) {
        let y0 = by * 2;
        let y1 = y0 + 1;
        for bx in 0..cw {
            let x0 = bx * 2;
            let x1 = x0 + 1;
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for &(py, px) in &[(y0, x0), (y0, x1), (y1, x0), (y1, x1)] {
                let idx = (py * w + px) * 3;
                r_sum += rgb[idx] as i32;
                g_sum += rgb[idx + 1] as i32;
                b_sum += rgb[idx + 2] as i32;
            }
            let r = r_sum / 4;
            let g = g_sum / 4;
            let b = b_sum / 4;
            let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            let uv_idx = by * cw + bx;
            u_plane[uv_idx] = u.clamp(16, 240) as u8;
            v_plane[uv_idx] = v.clamp(16, 240) as u8;
        }
    }

    out
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '_' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '?' => [0b01110, 0b10001, 0b00010, 0b00100, 0b00100, 0b00000, 0b00100],
        ' ' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        _ => [0b00000, 0b00000, 0b00100, 0b00100, 0b00000, 0b00000, 0b00000],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_exact_yuv420p_frame_size() {
        let ui = UiConfig::default();
        let renderer = SlateRenderer::new(640, 360, &ui);
        let frame = renderer.render(SlateKind::Connecting, "ATTEMPT 1/3");
        assert_eq!(frame.len(), 640 * 360 * 3 / 2);
    }
}
