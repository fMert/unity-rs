// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure Rust SVG/PNG asset loader, Unity 7 SSD button atlas rasterizer,
//! Ubuntu Aubergine wallpaper & Chameleon color extractor, and 2D text/shape helpers.

use super::apps;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use resvg::usvg;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};
use tiny_skia::{
    Color, FillRule, GradientStop, Paint, PathBuilder, Pixmap, Point, RadialGradient, SpreadMode,
    Stroke, Transform,
};

const SSD_ICON_SIZE: u32 = 24;
const SSD_COLS: usize = 3;
const SSD_ROWS: usize = 6;
const SSD_ATLAS_BYTES: usize =
    (SSD_ICON_SIZE as usize) * (SSD_ICON_SIZE as usize) * SSD_COLS * SSD_ROWS * 4;

static REGULAR_FONT: OnceLock<Option<FontArc>> = OnceLock::new();
static BOLD_FONT: OnceLock<Option<FontArc>> = OnceLock::new();

pub(crate) fn load_font(bold: bool) -> Option<&'static FontArc> {
    if bold {
        BOLD_FONT
            .get_or_init(|| {
                load_first_font(
                    &[
                        "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
                        "/usr/share/fonts/truetype/ubuntu/Ubuntu[wdth,wght].ttf",
                        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
                        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
                        "/usr/share/fonts/ubuntu/Ubuntu-B.ttf",
                        "/usr/share/fonts/ubuntu-family/Ubuntu-B.ttf",
                        "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf",
                        "/usr/share/fonts/liberation-sans/LiberationSans-Bold.ttf",
                        "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
                        "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
                        "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
                        "/usr/share/fonts/noto/NotoSans-Bold.ttf",
                    ],
                    &["Ubuntu:style=Bold", "sans-serif:style=Bold", "sans-serif"],
                )
            })
            .as_ref()
    } else {
        REGULAR_FONT
            .get_or_init(|| {
                load_first_font(
                    &[
                        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
                        "/usr/share/fonts/truetype/ubuntu/Ubuntu[wdth,wght].ttf",
                        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                        "/usr/share/fonts/ubuntu/Ubuntu-R.ttf",
                        "/usr/share/fonts/ubuntu-family/Ubuntu-R.ttf",
                        "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
                        "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
                        "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
                        "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
                        "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
                        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                    ],
                    &["Ubuntu:style=Regular", "sans-serif"],
                )
            })
            .as_ref()
    }
}

pub(crate) fn load_first_font(candidates: &[&str], fc_patterns: &[&str]) -> Option<FontArc> {
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(font) = FontArc::try_from_vec(bytes) {
                return Some(font);
            }
        }
    }
    for pattern in fc_patterns {
        let Ok(out) = Command::new("fc-match")
            .args(["-f", "%{file}", pattern])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            break;
        };
        if out.status.success() {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !path.is_empty() {
                if let Ok(bytes) = fs::read(&path) {
                    if let Ok(font) = FontArc::try_from_vec(bytes) {
                        return Some(font);
                    }
                }
            }
        }
    }
    None
}

/// Straight-alpha RGBA8 (`[R, G, B, A]`) raster image.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct AssetCache {
    images: HashMap<(PathBuf, u32, u32), Option<RgbaImage>>,
    icons: HashMap<(String, u32), Option<RgbaImage>>,
    ssd_atlas: Option<Option<Vec<u8>>>,
}

impl AssetCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load and rasterize an SVG or PNG image to `(w, h)`, cached by `(path, w, h)`.
    pub fn load_image(&mut self, path: &Path, w: u32, h: u32) -> Option<RgbaImage> {
        if w == 0 || h == 0 {
            return None;
        }
        let key = (path.to_path_buf(), w, h);
        if let Some(cached) = self.images.get(&key) {
            return cached.clone();
        }
        let loaded = load_image_uncached(path, w, h);
        self.images.insert(key, loaded.clone());
        loaded
    }

    /// Resolve and load a themed icon by name at `size x size`, cached by `(icon_name, size)`.
    pub fn load_icon(&mut self, icon_name: &str, size: u32) -> Option<RgbaImage> {
        if icon_name.trim().is_empty() || size == 0 {
            return None;
        }
        let key = (icon_name.to_string(), size);
        if let Some(cached) = self.icons.get(&key) {
            return cached.clone();
        }
        let loaded = apps::resolve_icon_path(icon_name, size)
            .and_then(|path| self.load_image(&path, size, size));
        self.icons.insert(key, loaded.clone());
        loaded
    }

    /// Load a Unity 7 theme/icon asset, preferring Yaru Unity assets then installed Unity icons.
    pub fn load_unity_asset(&mut self, filename: &str, w: u32, h: u32) -> Option<RgbaImage> {
        let mut dirs = vec![
            PathBuf::from("/usr/share/themes/Yaru/unity"),
            PathBuf::from("/usr/share/unity/icons"),
            PathBuf::from("/usr/local/share/themes/Yaru/unity"),
            PathBuf::from("/usr/local/share/unity/icons"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            let local = PathBuf::from(home).join(".local/share");
            dirs.push(local.join("themes/Yaru/unity"));
            dirs.push(local.join("unity/icons"));
        }
        for dir in dirs {
            let candidate = dir.join(filename);
            if candidate.is_file() {
                return self.load_image(&candidate, w, h);
            }
        }
        None
    }

    /// Render the 3x6 (72x144) Unity 7 SSD window button atlas from Yaru's unity SVGs
    /// into premultiplied BGRA bytes matching `decorations::ATLAS_BYTES`.
    pub fn load_ssd_button_atlas(&mut self) -> Option<Vec<u8>> {
        if let Some(cached) = &self.ssd_atlas {
            return cached.clone();
        }
        let atlas = render_ssd_button_atlas_from_dir(Path::new("/usr/share/themes/Yaru/unity"))
            .or_else(|| {
                render_ssd_button_atlas_from_dir(Path::new("/usr/local/share/themes/Yaru/unity"))
            });
        self.ssd_atlas = Some(atlas.clone());
        atlas
    }

    /// Load the configured wallpaper or generate Unity 7's Ubuntu Aubergine gradient,
    /// returning `(wallpaper, chameleon_rgb)`.
    pub fn load_wallpaper(&mut self, w: u32, h: u32) -> (RgbaImage, [u8; 3]) {
        let w = w.max(1);
        let h = h.max(1);
        let img = read_wallpaper_path()
            .and_then(|path| load_wallpaper_cover(&path, w, h))
            .unwrap_or_else(|| generate_aubergine_wallpaper(w, h));
        let chameleon = compute_chameleon_color(&img);
        (img, chameleon)
    }
}

fn render_ssd_button_atlas_from_dir(dir: &Path) -> Option<Vec<u8>> {
    const BUTTONS: [&str; SSD_COLS] = ["close", "minimize", "maximize"];
    const STATES: [&str; SSD_ROWS] = [
        "focused_normal",
        "focused_prelight",
        "focused_pressed",
        "unfocused",
        "unfocused_prelight",
        "unfocused_pressed",
    ];

    let mut atlas = vec![0u8; SSD_ATLAS_BYTES];
    let tile = SSD_ICON_SIZE as usize;
    let atlas_w = tile * SSD_COLS;

    for (col, btn) in BUTTONS.iter().enumerate() {
        for (row, state) in STATES.iter().enumerate() {
            let path = dir.join(format!("{btn}_{state}.svg"));
            let pixmap = render_svg_to_pixmap(&path, SSD_ICON_SIZE, SSD_ICON_SIZE)?;
            let src = pixmap.data();
            for y in 0..tile {
                for x in 0..tile {
                    let s = (y * tile + x) * 4;
                    let d = ((row * tile + y) * atlas_w + col * tile + x) * 4;
                    // `tiny_skia::Pixmap` is premultiplied RGBA; `decorations.rs` expects premultiplied BGRA.
                    atlas[d] = src[s + 2];
                    atlas[d + 1] = src[s + 1];
                    atlas[d + 2] = src[s];
                    atlas[d + 3] = src[s + 3];
                }
            }
        }
    }

    Some(atlas)
}

fn load_image_uncached(path: &Path, w: u32, h: u32) -> Option<RgbaImage> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("svg") | Some("svgz") => render_svg_to_pixmap(path, w, h).map(pixmap_to_rgba),
        Some("png") => decode_png_rgba(path).map(|img| scale_rgba_fit(&img, w, h)),
        _ => {
            // Try PNG first, then SVG as content fallback.
            decode_png_rgba(path)
                .map(|img| scale_rgba_fit(&img, w, h))
                .or_else(|| render_svg_to_pixmap(path, w, h).map(pixmap_to_rgba))
        }
    }
}

fn render_svg_to_pixmap(path: &Path, w: u32, h: u32) -> Option<Pixmap> {
    let bytes = fs::read(path).ok()?;
    render_svg_bytes_to_pixmap(&bytes, w, h)
}

fn render_svg_bytes_to_pixmap(bytes: &[u8], w: u32, h: u32) -> Option<Pixmap> {
    let opts = usvg::Options::default();
    let tree = usvg::Tree::from_data(bytes, &opts).ok()?;
    let size = tree.size();
    let svg_w = size.width().max(1.0);
    let svg_h = size.height().max(1.0);

    let scale = (w as f32 / svg_w).min(h as f32 / svg_h);
    let tx = (w as f32 - svg_w * scale) * 0.5;
    let ty = (h as f32 - svg_h * scale) * 0.5;
    let transform = Transform::from_translate(tx, ty).pre_scale(scale, scale);

    let mut pixmap = Pixmap::new(w, h)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

fn pixmap_to_rgba(pixmap: Pixmap) -> RgbaImage {
    let width = pixmap.width();
    let height = pixmap.height();
    let src = pixmap.data();
    let mut data = vec![0u8; src.len()];

    for (dst_px, src_px) in data.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let a = src_px[3];
        if a == 0 {
            continue;
        }
        if a == 255 {
            dst_px.copy_from_slice(src_px);
        } else {
            let a16 = a as u16;
            dst_px[0] = ((src_px[0] as u16 * 255 + a16 / 2) / a16).min(255) as u8;
            dst_px[1] = ((src_px[1] as u16 * 255 + a16 / 2) / a16).min(255) as u8;
            dst_px[2] = ((src_px[2] as u16 * 255 + a16 / 2) / a16).min(255) as u8;
            dst_px[3] = a;
        }
    }

    RgbaImage {
        width,
        height,
        data,
    }
}

fn decode_png_rgba(path: &Path) -> Option<RgbaImage> {
    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let dimensions = reader.info();
    if u64::from(dimensions.width) * u64::from(dimensions.height) > 64 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let width = info.width;
    let height = info.height;
    let pixels = (width as usize).checked_mul(height as usize)?;

    let mut data = Vec::with_capacity(pixels * 4);
    match info.color_type {
        png::ColorType::Rgba => {
            data.extend_from_slice(raw);
        }
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                data.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                data.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                data.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return None,
    }

    if data.len() != pixels * 4 {
        return None;
    }
    Some(RgbaImage {
        width,
        height,
        data,
    })
}

fn scale_rgba_fit(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    if src.width == dst_w && src.height == dst_h {
        return src.clone();
    }
    let scale = (dst_w as f32 / src.width.max(1) as f32)
        .min(dst_h as f32 / src.height.max(1) as f32);
    let draw_w = ((src.width as f32 * scale).round() as u32).clamp(1, dst_w);
    let draw_h = ((src.height as f32 * scale).round() as u32).clamp(1, dst_h);
    let scaled = resize_rgba_bilinear(src, draw_w, draw_h);

    if draw_w == dst_w && draw_h == dst_h {
        return scaled;
    }
    let ox = (dst_w - draw_w) / 2;
    let oy = (dst_h - draw_h) / 2;
    let mut data = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..draw_h {
        let src_row = (y * draw_w * 4) as usize;
        let dst_row = (((oy + y) * dst_w + ox) * 4) as usize;
        let row_bytes = (draw_w * 4) as usize;
        data[dst_row..dst_row + row_bytes].copy_from_slice(&scaled.data[src_row..src_row + row_bytes]);
    }
    RgbaImage {
        width: dst_w,
        height: dst_h,
        data,
    }
}

fn load_wallpaper_cover(path: &Path, dst_w: u32, dst_h: u32) -> Option<RgbaImage> {
    let mut reader = image::ImageReader::new(BufReader::new(File::open(path).ok()?))
        .with_guessed_format().ok()?;
    let src = if reader.format() == Some(image::ImageFormat::Png) {
        decode_png_rgba(path)?
    } else {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(256 * 1024 * 1024);
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        reader.limits(limits);
        let img = reader.decode().ok()?.into_rgba8();
        RgbaImage { width: img.width(), height: img.height(), data: img.into_raw() }
    };
    if src.width == dst_w && src.height == dst_h {
        return Some(src);
    }
    let scale = (dst_w as f32 / src.width.max(1) as f32)
        .max(dst_h as f32 / src.height.max(1) as f32);
    let crop_w = (dst_w as f32 / scale).min(src.width as f32);
    let crop_h = (dst_h as f32 / scale).min(src.height as f32);
    let crop_x = (src.width as f32 - crop_w) * 0.5;
    let crop_y = (src.height as f32 - crop_h) * 0.5;
    Some(sample_rgba_region(&src, crop_x, crop_y, crop_w, crop_h, dst_w, dst_h))
}

fn resize_rgba_bilinear(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    sample_rgba_region(
        src,
        0.0,
        0.0,
        src.width as f32,
        src.height as f32,
        dst_w,
        dst_h,
    )
}

fn sample_rgba_region(
    src: &RgbaImage,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    dst_w: u32,
    dst_h: u32,
) -> RgbaImage {
    let mut data = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let sw = src.width.max(1) as i32;
    let sh = src.height.max(1) as i32;

    for y in 0..dst_h {
        let fy = ry + ((y as f32 + 0.5) * rh / dst_h as f32) - 0.5;
        let y0 = (fy.floor() as i32).clamp(0, sh - 1);
        let y1 = (y0 + 1).clamp(0, sh - 1);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        for x in 0..dst_w {
            let fx = rx + ((x as f32 + 0.5) * rw / dst_w as f32) - 0.5;
            let x0 = (fx.floor() as i32).clamp(0, sw - 1);
            let x1 = (x0 + 1).clamp(0, sw - 1);
            let tx = (fx - x0 as f32).clamp(0.0, 1.0);

            let p00 = premul_sample(src, x0, y0);
            let p10 = premul_sample(src, x1, y0);
            let p01 = premul_sample(src, x0, y1);
            let p11 = premul_sample(src, x1, y1);

            let w00 = (1.0 - tx) * (1.0 - ty);
            let w10 = tx * (1.0 - ty);
            let w01 = (1.0 - tx) * ty;
            let w11 = tx * ty;

            let pr = p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11;
            let pg = p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11;
            let pb = p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11;
            let a = (p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11).clamp(0.0, 1.0);

            let idx = ((y * dst_w + x) * 4) as usize;
            if a > 1e-5 {
                data[idx] = ((pr / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                data[idx + 1] = ((pg / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                data[idx + 2] = ((pb / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                data[idx + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    RgbaImage {
        width: dst_w,
        height: dst_h,
        data,
    }
}

#[inline]
fn premul_sample(src: &RgbaImage, x: i32, y: i32) -> [f32; 4] {
    let idx = ((y as u32 * src.width + x as u32) * 4) as usize;
    let a = src.data[idx + 3] as f32 / 255.0;
    [
        (src.data[idx] as f32 / 255.0) * a,
        (src.data[idx + 1] as f32 / 255.0) * a,
        (src.data[idx + 2] as f32 / 255.0) * a,
        a,
    ]
}

fn read_wallpaper_path() -> Option<PathBuf> {
    let output = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.background", "picture-uri"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8(output.stdout).ok()?;
    let trimmed = raw.trim().trim_matches('\'').trim_matches('"');
    let path_str = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let decoded = percent_decode(path_str);
    let path = PathBuf::from(decoded);
    path.is_file().then_some(path)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn generate_aubergine_wallpaper(w: u32, h: u32) -> RgbaImage {
    let mut pixmap = match Pixmap::new(w, h) {
        Some(p) => p,
        None => {
            return RgbaImage {
                width: w,
                height: h,
                data: [0x2c, 0x00, 0x1e, 0xff].repeat((w * h) as usize),
            };
        }
    };

    let cx = w as f32 * 0.62;
    let cy = h as f32 * 0.36;
    let radius = (w.max(h) as f32) * 0.85;
    let stops = vec![
        GradientStop::new(0.0, Color::from_rgba8(0x5e, 0x27, 0x50, 0xff)),
        GradientStop::new(0.55, Color::from_rgba8(0x2c, 0x00, 0x1e, 0xff)),
        GradientStop::new(1.0, Color::from_rgba8(0x1a, 0x00, 0x11, 0xff)),
    ];

    if let Some(shader) = RadialGradient::new(
        Point::from_xy(cx, cy),
        Point::from_xy(cx, cy),
        radius.max(1.0),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let paint = Paint {
            shader,
            anti_alias: false,
            ..Paint::default()
        };
        if let Some(rect) = tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32) {
            pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    } else {
        pixmap.fill(Color::from_rgba8(0x2c, 0x00, 0x1e, 0xff));
    }

    pixmap_to_rgba(pixmap)
}

/// Compute Unity 7's Chameleon average tint RGB from a wallpaper image.
pub fn compute_chameleon_color(img: &RgbaImage) -> [u8; 3] {
    if img.width == 0 || img.height == 0 || img.data.len() < 4 {
        return [0x38, 0x10, 0x2a];
    }
    let step_x = (img.width / 32).max(1);
    let step_y = (img.height / 32).max(1);
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut count = 0u64;

    let mut y = 0;
    while y < img.height {
        let mut x = 0;
        while x < img.width {
            let idx = ((y * img.width + x) * 4) as usize;
            sum_r += img.data[idx] as u64;
            sum_g += img.data[idx + 1] as u64;
            sum_b += img.data[idx + 2] as u64;
            count += 1;
            x += step_x;
        }
        y += step_y;
    }

    if count == 0 {
        return [0x38, 0x10, 0x2a];
    }
    [
        (sum_r / count) as u8,
        (sum_g / count) as u8,
        (sum_b / count) as u8,
    ]
}

/// Measure horizontal advance width of `text` in pixels.
pub fn measure_text(text: &str, px_size: f32, bold: bool) -> i32 {
    if text.is_empty() || px_size <= 0.0 {
        return 0;
    }
    let Some(font) = load_font(bold) else {
        return (text.chars().count() as f32 * px_size * 0.55).ceil() as i32;
    };
    let scale = PxScale::from(px_size);
    let scaled = font.as_scaled(scale);
    let mut width = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, gid);
        }
        width += scaled.h_advance(gid);
        prev = Some(gid);
    }
    width.ceil().max(0.0) as i32
}

/// Render antialiased UTF-8 text into a premultiplied RGBA8 buffer (`Fourcc::Abgr8888` / `tiny_skia::Pixmap`),
/// truncating cleanly with `…` at `max_x`. `(x, y)` is the top-left origin of the text line.
#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    buf: &mut [u8],
    stride: usize,
    buf_w: i32,
    buf_h: i32,
    text: &str,
    x: i32,
    y: i32,
    px_size: f32,
    bold: bool,
    color: [u8; 4],
    max_x: i32,
) {
    if text.is_empty() || px_size <= 0.0 || color[3] == 0 || x >= max_x || buf_w <= 0 || buf_h <= 0 {
        return;
    }
    let Some(font) = load_font(bold) else {
        return;
    };

    let scale = PxScale::from(px_size);
    let scaled = font.as_scaled(scale);
    let limit_x = max_x.min(buf_w) as f32;
    let ellipsis_w = scaled.h_advance(font.glyph_id('…'));

    let mut chars: Vec<char> = Vec::new();
    let mut pen_x = x as f32;
    let mut prev_id = None;
    let mut truncated = false;

    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        let kern = prev_id.map_or(0.0, |p| scaled.kern(p, gid));
        let adv = scaled.h_advance(gid);
        if pen_x + kern + adv > limit_x {
            truncated = true;
            break;
        }
        pen_x += kern + adv;
        prev_id = Some(gid);
        chars.push(ch);
    }

    if truncated {
        while !chars.is_empty() && pen_x + ellipsis_w > limit_x {
            if let Some(popped) = chars.pop() {
                pen_x = (pen_x - scaled.h_advance(font.glyph_id(popped))).max(x as f32);
            }
        }
        if pen_x + ellipsis_w <= limit_x {
            chars.push('…');
        }
    }

    let baseline_y = (y as f32 + scaled.ascent()).round();
    let base_alpha = color[3] as f32 / 255.0;
    let mut draw_x = x as f32;
    let mut prev = None;

    for ch in chars {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            draw_x += scaled.kern(p, gid);
        }
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(draw_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let bx = bounds.min.x.floor() as i32;
            let by = bounds.min.y.floor() as i32;
            outlined.draw(|gx, gy, cov| {
                let sa = cov.clamp(0.0, 1.0) * base_alpha;
                if sa <= 0.0 {
                    return;
                }
                let px = bx + gx as i32;
                let py = by + gy as i32;
                if px >= 0 && px < buf_w && px < max_x && py >= 0 && py < buf_h {
                    blend_premul_over(buf, stride, px, py, [color[0], color[1], color[2]], sa);
                }
            });
        }
        draw_x += scaled.h_advance(gid);
        prev = Some(gid);
    }
}

/// Composite a straight-alpha `RgbaImage` onto a premultiplied RGBA8 destination buffer (`dst_w * 4` stride).
pub fn blit_rgba(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    src: &RgbaImage,
    dx: i32,
    dy: i32,
    alpha_mul: f32,
) {
    let alpha_mul = alpha_mul.clamp(0.0, 1.0);
    if alpha_mul <= 0.0 || dst_w <= 0 || dst_h <= 0 || src.width == 0 || src.height == 0 {
        return;
    }
    let stride = (dst_w as usize) * 4;
    let sw = src.width as i32;
    let sh = src.height as i32;

    let x_start = (-dx).max(0);
    let y_start = (-dy).max(0);
    let x_end = sw.min(dst_w - dx);
    let y_end = sh.min(dst_h - dy);
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    for sy in y_start..y_end {
        let py = dy + sy;
        for sx in x_start..x_end {
            let px = dx + sx;
            let s_idx = ((sy as u32 * src.width + sx as u32) * 4) as usize;
            let sa = (src.data[s_idx + 3] as f32 / 255.0) * alpha_mul;
            if sa <= 0.0 {
                continue;
            }
            let rgb = [src.data[s_idx], src.data[s_idx + 1], src.data[s_idx + 2]];
            blend_premul_over(dst, stride, px, py, rgb, sa);
        }
    }
}

#[inline]
fn blend_premul_over(buf: &mut [u8], stride: usize, x: i32, y: i32, rgb: [u8; 3], sa: f32) {
    let idx = (y as usize) * stride + (x as usize) * 4;
    if idx + 4 > buf.len() {
        return;
    }
    let inv = 1.0 - sa;
    let da = buf[idx + 3] as f32 / 255.0;
    buf[idx] = (rgb[0] as f32 * sa + buf[idx] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 1] = (rgb[1] as f32 * sa + buf[idx + 1] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 2] = (rgb[2] as f32 * sa + buf[idx + 2] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 3] = ((sa + da * inv) * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Fill an antialiased rounded rectangle onto a `tiny_skia::Pixmap`.
pub fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: Color,
) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Stroke an antialiased rounded rectangle outline onto a `tiny_skia::Pixmap`.
#[allow(clippy::too_many_arguments)]
pub fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    color: Color,
) {
    if width <= 0.0 {
        return;
    }
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.max(0.0).min(w * 0.5).min(h * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.01 {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
        pb.close();
        return pb.finish();
    }
    // Standard cubic Bezier quarter-circle approximation: k = 4/3 * (sqrt(2) - 1).
    let k = r * 0.552_284_8;
    let x1 = x + w;
    let y1 = y + h;

    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_png_wallpapers_are_decoded_by_content_and_cropped() {
        let path = std::env::temp_dir().join(format!("unity-wallpaper-{}.dat", std::process::id()));
        let img = image::RgbImage::from_pixel(20, 10, image::Rgb([240, 32, 16]));
        for format in [image::ImageFormat::Jpeg, image::ImageFormat::WebP, image::ImageFormat::Bmp] {
            img.save_with_format(&path, format).unwrap();
            let cover = load_wallpaper_cover(&path, 8, 8).unwrap();
            assert_eq!((cover.width, cover.height), (8, 8));
            assert!(cover.data[0] > 220);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn aubergine_wallpaper_and_chameleon_color_are_authentic() {
        let img = generate_aubergine_wallpaper(160, 90);
        assert_eq!(img.width, 160);
        assert_eq!(img.height, 90);
        assert_eq!(img.data.len(), 160 * 90 * 4);
        let [r, g, b] = compute_chameleon_color(&img);
        // Aubergine is purple: red and blue clearly exceed green.
        assert!(r > g + 15 && b > g + 10, "expected aubergine tint, got [{r}, {g}, {b}]");
    }

    #[test]
    fn svg_rasterization_and_blit_work() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24">
            <rect x="2" y="2" width="20" height="20" fill="#e95420"/>
        </svg>"##;
        let pixmap = render_svg_bytes_to_pixmap(svg, 24, 24).expect("svg should render");
        let rgba = pixmap_to_rgba(pixmap);
        let center = (12 * 24 + 12) * 4;
        assert_eq!(&rgba.data[center..center + 4], &[0xe9, 0x54, 0x20, 0xff]);

        let mut dst = vec![0u8; 32 * 32 * 4];
        blit_rgba(&mut dst, 32, 32, &rgba, 4, 4, 1.0);
        let dst_center = (16 * 32 + 16) * 4;
        assert_eq!(&dst[dst_center..dst_center + 4], &[0xe9, 0x54, 0x20, 0xff]);
    }

    #[test]
    fn rounded_rect_and_text_helpers_render_pixels() {
        let mut pixmap = Pixmap::new(120, 40).unwrap();
        fill_rounded_rect(
            &mut pixmap,
            2.0,
            2.0,
            116.0,
            36.0,
            8.0,
            Color::from_rgba8(0x2c, 0x00, 0x1e, 0xff),
        );
        stroke_rounded_rect(
            &mut pixmap,
            2.0,
            2.0,
            116.0,
            36.0,
            8.0,
            1.5,
            Color::from_rgba8(0xe9, 0x54, 0x20, 0xff),
        );
        let w = measure_text("Unity 7", 14.0, true);
        assert!(w > 20);
        let stride = 120 * 4;
        draw_text(
            pixmap.data_mut(),
            stride,
            120,
            40,
            "Unity 7",
            10,
            10,
            14.0,
            true,
            [0xff, 0xff, 0xff, 0xff],
            110,
        );
        // Verify top-left corner outside rounded corner stayed transparent.
        assert_eq!(pixmap.data()[3], 0);
        // Verify interior is opaque.
        let mid = (20 * 120 + 60) * 4;
        assert_eq!(pixmap.data()[mid + 3], 255);
    }

    #[test]
    fn ssd_atlas_renders_exact_decorations_size() {
        let dir = std::env::temp_dir().join(format!("unity-rs-atlas-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24">
            <circle cx="12" cy="12" r="9" fill="#e95420"/>
        </svg>"##;
        for btn in ["close", "minimize", "maximize"] {
            for state in [
                "focused_normal",
                "focused_prelight",
                "focused_pressed",
                "unfocused",
                "unfocused_prelight",
                "unfocused_pressed",
            ] {
                fs::write(dir.join(format!("{btn}_{state}.svg")), svg).unwrap();
            }
        }
        let atlas = render_ssd_button_atlas_from_dir(&dir).expect("atlas should render");
        assert_eq!(atlas.len(), SSD_ATLAS_BYTES);
        // Center of tile (0, 0): BGRA premultiplied for #e95420 -> B=0x20, G=0x54, R=0xe9, A=0xff.
        let idx = ((12 * 72) + 12) * 4;
        assert_eq!(&atlas[idx..idx + 4], &[0x20, 0x54, 0xe9, 0xff]);
        let _ = fs::remove_dir_all(&dir);
    }
}
