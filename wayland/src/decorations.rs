// SPDX-License-Identifier: GPL-3.0-or-later
//! Unity 7 Server-Side Window Decorations (SSD) renderer & hit-tester.
//!
//! Renders Unity 7's Yaru/Ambiance dark titlebar with left-aligned Close (orange),
//! Minimize, and Maximize buttons, antialiased Ubuntu Bold UTF-8 title text,
//! and soft active/inactive drop shadows into cached Smithay `MemoryRenderBuffer`s.
//! Maximized, fullscreen, CSD, and override-redirect windows are never decorated.

use crate::{grabs::ResizeEdge, window_ext};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    desktop::Window,
    input::pointer::CursorIcon,
    utils::{Logical, Point, Rectangle, Scale, Size, Transform},
};
use std::sync::OnceLock;

pub const TITLEBAR_HEIGHT: i32 = 28;
pub const BORDER_WIDTH: i32 = 1;
pub const RESIZE_MARGIN: i32 = 6;
const SHADOW_SIZE: i32 = 12;
const CORNER_RADIUS: i32 = 6;
const BTN_RADIUS: i32 = 7;
const BTN_Y: i32 = TITLEBAR_HEIGHT / 2;
const BTN_CLOSE_X: i32 = 16;
const BTN_MIN_X: i32 = 40;
const BTN_MAX_X: i32 = 64;
const TITLE_LEFT_X: i32 = 82;
const ICON: usize = 24;
pub const ATLAS_BYTES: usize = ICON * ICON * 3 * 6 * 4;

static TITLE_FONT: OnceLock<Option<FontArc>> = OnceLock::new();

fn load_title_font() -> Option<&'static FontArc> {
    TITLE_FONT
        .get_or_init(|| {
            crate::shell::assets::load_first_font(
                &[
                    "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoHit {
    Close,
    Minimize,
    Maximize,
    Titlebar,
    Resize(ResizeEdge),
}

pub struct CachedDeco {
    pub width: i32,
    pub height: i32,
    pub active: bool,
    pub title: String,
    button_state: Option<(DecoHit, bool)>,
    pub titlebar: MemoryRenderBuffer,
    pub border_side: MemoryRenderBuffer,
    pub border_bottom: MemoryRenderBuffer,
    pub shadow_left: MemoryRenderBuffer,
    pub shadow_right: MemoryRenderBuffer,
    pub shadow_bottom: MemoryRenderBuffer,
}

pub fn should_decorate(window: &Window, ssd_enabled: bool) -> bool {
    if !ssd_enabled {
        return false;
    }
    if window_ext::window_is_override_redirect(window)
        || window_ext::window_is_maximized(window)
        || window_ext::window_is_fullscreen(window)
        || !window_ext::window_is_decorated(window)
        || window_ext::window_app_id(window) == "unity-wayland-shell"
        || window_ext::window_title(window) == "unity-wayland-shell"
    {
        return false;
    }
    let size = window.geometry().size;
    size.w > 0 && size.h > 0
}

pub fn cursor_for_hit(hit: DecoHit) -> CursorIcon {
    match hit {
        DecoHit::Close | DecoHit::Minimize | DecoHit::Maximize => CursorIcon::Pointer,
        DecoHit::Titlebar => CursorIcon::Default,
        DecoHit::Resize(edge) => {
            if edge == ResizeEdge::TOP_LEFT || edge == ResizeEdge::BOTTOM_RIGHT {
                CursorIcon::NwseResize
            } else if edge == ResizeEdge::TOP_RIGHT || edge == ResizeEdge::BOTTOM_LEFT {
                CursorIcon::NeswResize
            } else if edge.intersects(ResizeEdge::LEFT | ResizeEdge::RIGHT) {
                CursorIcon::EwResize
            } else {
                CursorIcon::NsResize
            }
        }
    }
}

/// Hit-test pointer coordinates against a decorated window's titlebar, buttons, and resize edges.
pub fn hit_test(
    win_loc: Point<i32, Logical>,
    win_size: Size<i32, Logical>,
    pos: Point<f64, Logical>,
) -> Option<DecoHit> {
    let x = pos.x;
    let y = pos.y;
    let left = win_loc.x as f64;
    let right = (win_loc.x + win_size.w) as f64;
    let top = (win_loc.y - TITLEBAR_HEIGHT) as f64;
    let client_top = win_loc.y as f64;
    let bottom = (win_loc.y + win_size.h) as f64;
    let margin = RESIZE_MARGIN as f64;

    if x < left - margin || x > right + margin || y < top - margin || y > bottom + margin {
        return None;
    }

    let inside_client = x >= left + 1.0 && x <= right - 1.0 && y >= client_top && y <= bottom - 1.0;
    if inside_client {
        return None;
    }

    let mut edge = ResizeEdge::empty();
    if x < left + 2.0 {
        edge |= ResizeEdge::LEFT;
    } else if x > right - 2.0 {
        edge |= ResizeEdge::RIGHT;
    }
    if y < top + 3.0 {
        edge |= ResizeEdge::TOP;
    } else if y > bottom - 2.0 {
        edge |= ResizeEdge::BOTTOM;
    }
    if !edge.is_empty() {
        return Some(DecoHit::Resize(edge));
    }

    if y >= top && y < client_top && x >= left && x <= right {
        if win_size.w + BORDER_WIDTH * 2 < BTN_MAX_X + BTN_RADIUS + 8 {
            return Some(DecoHit::Titlebar);
        }
        let rx = x - left + BORDER_WIDTH as f64;
        let ry = y - top;
        let r2 = ((BTN_RADIUS + 2) * (BTN_RADIUS + 2)) as f64;
        for (bx, hit) in [
            (BTN_CLOSE_X as f64, DecoHit::Close),
            (BTN_MIN_X as f64, DecoHit::Minimize),
            (BTN_MAX_X as f64, DecoHit::Maximize),
        ] {
            let dx = rx - bx;
            let dy = ry - BTN_Y as f64;
            if dx * dx + dy * dy <= r2 {
                return Some(hit);
            }
        }
        return Some(DecoHit::Titlebar);
    }

    None
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

fn put_pixel(buf: &mut [u8], stride: usize, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 {
        return;
    }
    let idx = y as usize * stride + x as usize * 4;
    if idx + 4 <= buf.len() {
        buf[idx..idx + 4].copy_from_slice(&rgba);
    }
}

fn blend_pixel(buf: &mut [u8], stride: usize, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 {
        return;
    }
    let idx = y as usize * stride + x as usize * 4;
    if idx + 4 > buf.len() {
        return;
    }
    let a = rgba[3] as f32 / 255.0;
    let inv = 1.0 - a;
    buf[idx] = (rgba[0] as f32 * a + buf[idx] as f32 * inv) as u8;
    buf[idx + 1] = (rgba[1] as f32 * a + buf[idx + 1] as f32 * inv) as u8;
    buf[idx + 2] = (rgba[2] as f32 * a + buf[idx + 2] as f32 * inv) as u8;
    buf[idx + 3] = 255;
}

fn draw_circle_button(
    buf: &mut [u8],
    stride: usize,
    cx: i32,
    top_rgb: [u8; 3],
    bot_rgb: [u8; 3],
    ring_rgb: [u8; 3],
) {
    let (cy, r) = (BTN_Y, BTN_RADIUS);
    let rf = r as f32;
    for dy in -r..=r {
        for dx in -r..=r {
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            if dist > rf + 0.5 {
                continue;
            }
            let t = ((dy + r) as f32 / (2.0 * rf)).clamp(0.0, 1.0);
            let rgb = if dist > rf - 1.0 {
                ring_rgb
            } else {
                [
                    lerp_u8(top_rgb[0], bot_rgb[0], t),
                    lerp_u8(top_rgb[1], bot_rgb[1], t),
                    lerp_u8(top_rgb[2], bot_rgb[2], t),
                ]
            };
            let alpha = ((rf + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
            blend_pixel(buf, stride, cx + dx, cy + dy, [rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
}

fn draw_title_text(
    buf: &mut [u8],
    stride: usize,
    width: i32,
    title: &str,
    active: bool,
) {
    if title.is_empty() || width < TITLE_LEFT_X + 24 {
        return;
    }
    let Some(font) = load_title_font() else {
        return;
    };
    let scale = PxScale::from(14.0);
    let scaled = font.as_scaled(scale);
    let max_x = (width - 12) as f32;
    let baseline_y = ((TITLEBAR_HEIGHT as f32 + scaled.ascent() + scaled.descent()) * 0.5).round();

    let fg = if active {
        [0xdf, 0xdb, 0xd2]
    } else {
        [0x9e, 0x9b, 0x93]
    };
    let shadow = [0x1c, 0x1b, 0x18];

    // Measure and truncate with ellipsis if needed.
    let ellipsis_w = scaled.h_advance(font.glyph_id('…'));
    let mut rendered_chars: Vec<char> = Vec::new();
    let mut pen_x = TITLE_LEFT_X as f32;
    let mut prev_id = None;
    let mut truncated = false;
    for ch in title.chars() {
        let gid = font.glyph_id(ch);
        let kern = prev_id.map_or(0.0, |p| scaled.kern(p, gid));
        let adv = scaled.h_advance(gid);
        if pen_x + kern + adv > max_x - ellipsis_w {
            truncated = true;
            break;
        }
        pen_x += kern + adv;
        prev_id = Some(gid);
        rendered_chars.push(ch);
    }
    if truncated {
        rendered_chars.push('…');
    }

    let mut x = TITLE_LEFT_X as f32;
    let mut prev = None;
    for ch in rendered_chars {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, gid);
        }
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let bx = bounds.min.x.floor() as i32;
            let by = bounds.min.y.floor() as i32;
            outlined.draw(|gx, gy, cov| {
                let a = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                if a == 0 {
                    return;
                }
                let px = bx + gx as i32;
                let py = by + gy as i32;
                if px >= TITLE_LEFT_X && px < width - 8 && (2..TITLEBAR_HEIGHT - 2).contains(&py) {
                    if active {
                        blend_pixel(buf, stride, px, py + 1, [shadow[0], shadow[1], shadow[2], a / 2]);
                    }
                    blend_pixel(buf, stride, px, py, [fg[0], fg[1], fg[2], a]);
                }
            });
        }
        x += scaled.h_advance(gid);
        prev = Some(gid);
    }
}

/// Rasterize Unity 7 Yaru/Ambiance titlebar into an ABGR8888 (RGBA byte-order) buffer.
fn rasterize_titlebar(width: i32, active: bool, title: &str, atlas: &[u8], button_state: Option<(DecoHit, bool)>) -> Vec<u8> {
    let w = width.max(1);
    let h = TITLEBAR_HEIGHT;
    let stride = (w as usize) * 4;
    let mut buf = vec![0u8; stride * (h as usize)];

    let (top_c, bot_c, hi_c, border_c) = if active {
        ([0x4c, 0x4b, 0x46], [0x3c, 0x3b, 0x37], [0x5d, 0x5c, 0x56], [0x26, 0x25, 0x22])
    } else {
        ([0x40, 0x3f, 0x3b], [0x38, 0x37, 0x33], [0x4a, 0x49, 0x45], [0x2c, 0x2b, 0x28])
    };

    let r = CORNER_RADIUS.min(w / 2).min(h / 2) as f32;
    for y in 0..h {
        let t = y as f32 / (h - 1).max(1) as f32;
        let grad = [
            lerp_u8(top_c[0], bot_c[0], t),
            lerp_u8(top_c[1], bot_c[1], t),
            lerp_u8(top_c[2], bot_c[2], t),
        ];
        for x in 0..w {
            let mut alpha = 255u8;
            let mut is_corner_border = false;
            if y < CORNER_RADIUS && (x < CORNER_RADIUS || x >= w - CORNER_RADIUS) {
                let cx = if x < CORNER_RADIUS {
                    r - 0.5
                } else {
                    w as f32 - r - 0.5
                };
                let cy = r - 0.5;
                let dist = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                if dist > r + 0.5 {
                    continue;
                }
                if dist > r - 1.0 {
                    is_corner_border = true;
                }
                alpha = ((r + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
            }
            let rgb = if is_corner_border || y == 0 || x == 0 || x == w - 1 || y == h - 1 {
                border_c
            } else if y == 1 {
                hi_c
            } else {
                grad
            };
            put_pixel(&mut buf, stride, x, y, [rgb[0], rgb[1], rgb[2], alpha]);
        }
    }

    if w >= BTN_MAX_X + BTN_RADIUS + 8 && atlas.len() == ATLAS_BYTES {
        let buttons = [(BTN_CLOSE_X, DecoHit::Close), (BTN_MIN_X, DecoHit::Minimize), (BTN_MAX_X, DecoHit::Maximize)];
        for (col, (cx, hit)) in buttons.into_iter().enumerate() {
            let state = match button_state {
                Some((hover, pressed)) if hit == hover => 1 + usize::from(pressed),
                _ => 0,
            };
            let row = state + if active { 0 } else { 3 };
            for y in 0..ICON {
                for x in 0..ICON {
                    let src = ((row * ICON + y) * 3 * ICON + col * ICON + x) * 4;
                    let dx = cx as usize + x - ICON / 2;
                    let dy = BTN_Y as usize + y - ICON / 2;
                    let dst = dy * stride + dx * 4;
                    let inv = 255 - atlas[src + 3] as u16;
                    for c in 0..3 {
                        let value = atlas[src + 2 - c] as u16 + buf[dst + c] as u16 * inv / 255;
                        buf[dst + c] = value.min(255) as u8;
                    }
                }
            }
        }
    } else if w >= BTN_MAX_X + BTN_RADIUS + 8 {
        let glyph = if active {
            [0x2b, 0x29, 0x26, 255]
        } else {
            [0x2a, 0x29, 0x26, 200]
        };

        if active {
            draw_circle_button(
                &mut buf,
                stride,
                BTN_CLOSE_X,
                [0xec, 0x62, 0x33],
                [0xd6, 0x45, 0x15],
                [0x26, 0x25, 0x22],
            );
        } else {
            draw_circle_button(
                &mut buf,
                stride,
                BTN_CLOSE_X,
                [0x54, 0x53, 0x4e],
                [0x48, 0x47, 0x43],
                [0x2b, 0x2a, 0x27],
            );
        }
        for d in -3..=3 {
            blend_pixel(&mut buf, stride, BTN_CLOSE_X + d, BTN_Y + d, glyph);
            blend_pixel(&mut buf, stride, BTN_CLOSE_X + d, BTN_Y - d, glyph);
        }

        let (btn_top, btn_bot, btn_ring) = if active {
            ([0x6c, 0x6b, 0x66], [0x55, 0x54, 0x4f], [0x26, 0x25, 0x22])
        } else {
            ([0x4f, 0x4e, 0x49], [0x45, 0x44, 0x40], [0x2b, 0x2a, 0x27])
        };
        draw_circle_button(&mut buf, stride, BTN_MIN_X, btn_top, btn_bot, btn_ring);
        for dx in -3..=3 {
            blend_pixel(&mut buf, stride, BTN_MIN_X + dx, BTN_Y + 1, glyph);
        }

        draw_circle_button(&mut buf, stride, BTN_MAX_X, btn_top, btn_bot, btn_ring);
        for d in -3..=3 {
            blend_pixel(&mut buf, stride, BTN_MAX_X + d, BTN_Y - 3, glyph);
            blend_pixel(&mut buf, stride, BTN_MAX_X + d, BTN_Y + 3, glyph);
            blend_pixel(&mut buf, stride, BTN_MAX_X - 3, BTN_Y + d, glyph);
            blend_pixel(&mut buf, stride, BTN_MAX_X + 3, BTN_Y + d, glyph);
        }
    }

    draw_title_text(&mut buf, stride, w, title, active);
    buf
}

fn make_solid_buffer(width: i32, height: i32, rgba: [u8; 4]) -> MemoryRenderBuffer {
    let w = width.max(1);
    let h = height.max(1);
    let mut mem = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        mem.extend_from_slice(&rgba);
    }
    MemoryRenderBuffer::from_slice(
        &mem,
        Fourcc::Abgr8888,
        (w, h),
        1,
        Transform::Normal,
        Some(vec![Rectangle::from_size((w, h).into())]),
    )
}

fn make_shadow_strip(width: i32, height: i32, active: bool, horizontal: bool, reverse: bool) -> MemoryRenderBuffer {
    let w = width.max(1);
    let h = height.max(1);
    let max_alpha = if active { 115.0f32 } else { 55.0f32 };
    let mut mem = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let t = if horizontal {
                let d = if reverse { (w - 1 - x) as f32 } else { x as f32 };
                (d / w as f32).clamp(0.0, 1.0)
            } else {
                let d = if reverse { (h - 1 - y) as f32 } else { y as f32 };
                (d / h as f32).clamp(0.0, 1.0)
            };
            // Smooth quadratic falloff matching Unity's soft window shadow.
            let falloff = (1.0 - t) * (1.0 - t);
            let a = (max_alpha * falloff).round().clamp(0.0, 255.0) as u8;
            let idx = (y as usize * w as usize + x as usize) * 4;
            mem[idx + 3] = a;
        }
    }
    MemoryRenderBuffer::from_slice(&mem, Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None)
}

/// Build or reuse cached decoration & drop-shadow render elements for a single window.
pub fn render_window_decorations(
    renderer: &mut GlesRenderer,
    window: &Window,
    win_loc: Point<i32, Logical>,
    scale: Scale<f64>,
    unity: &crate::Unity,
    hovered: Option<(u64, DecoHit)>,
) -> Vec<MemoryRenderBufferRenderElement<GlesRenderer>> {
    if !should_decorate(window, unity.ssd_enabled) {
        return Vec::new();
    }
    let size = window.geometry().size;
    let total_w = size.w + BORDER_WIDTH * 2;
    let total_h = size.h + TITLEBAR_HEIGHT + BORDER_WIDTH;
    let active = window_ext::window_is_activated(window);
    let mut title = window_ext::window_title(window);
    if title.is_empty() {
        title = window_ext::window_app_id(window);
    }

    let meta = window_ext::WindowMeta::get_or_init(window);
    let button_state = hovered.filter(|(id, hit)| *id == meta.id && matches!(hit, DecoHit::Close | DecoHit::Minimize | DecoHit::Maximize))
        .map(|(_, hit)| (hit, unity.pressed_decoration == hovered));
    let mut guard = meta.inner.lock().unwrap();
    let needs_rebuild = match guard.deco_cache.as_ref() {
        Some(c) => c.width != total_w || c.height != size.h || c.active != active || c.title != title || c.button_state != button_state,
        None => true,
    };
    if needs_rebuild {
        let title_bytes = rasterize_titlebar(total_w, active, &title, &unity.button_atlas, button_state);
        let titlebar = MemoryRenderBuffer::from_slice(
            &title_bytes,
            Fourcc::Abgr8888,
            (total_w, TITLEBAR_HEIGHT),
            1,
            Transform::Normal,
            None,
        );
        let border_rgba = if active {
            [0x26, 0x25, 0x22, 255]
        } else {
            [0x2c, 0x2b, 0x28, 255]
        };
        let border_side = make_solid_buffer(BORDER_WIDTH, size.h + BORDER_WIDTH, border_rgba);
        let border_bottom = make_solid_buffer(total_w, BORDER_WIDTH, border_rgba);
        let shadow_left = make_shadow_strip(SHADOW_SIZE, total_h, active, true, true);
        let shadow_right = make_shadow_strip(SHADOW_SIZE, total_h, active, true, false);
        let shadow_bottom = make_shadow_strip(total_w, SHADOW_SIZE, active, false, false);
        guard.deco_cache = Some(CachedDeco {
            width: total_w,
            height: size.h,
            active,
            title,
            button_state,
            titlebar,
            border_side,
            border_bottom,
            shadow_left,
            shadow_right,
            shadow_bottom,
        });
    }

    let cache = guard.deco_cache.as_ref().unwrap();
    let mut elems = Vec::with_capacity(7);
    let specs: [(&MemoryRenderBuffer, Point<i32, Logical>); 7] = [
        (&cache.titlebar, Point::from((win_loc.x - BORDER_WIDTH, win_loc.y - TITLEBAR_HEIGHT))),
        (&cache.border_side, Point::from((win_loc.x - BORDER_WIDTH, win_loc.y))),
        (&cache.border_side, Point::from((win_loc.x + size.w, win_loc.y))),
        (&cache.border_bottom, Point::from((win_loc.x - BORDER_WIDTH, win_loc.y + size.h))),
        (&cache.shadow_left, Point::from((win_loc.x - BORDER_WIDTH - SHADOW_SIZE, win_loc.y - TITLEBAR_HEIGHT + 4))),
        (&cache.shadow_right, Point::from((win_loc.x + size.w + BORDER_WIDTH, win_loc.y - TITLEBAR_HEIGHT + 4))),
        (&cache.shadow_bottom, Point::from((win_loc.x - BORDER_WIDTH, win_loc.y + size.h + BORDER_WIDTH))),
    ];
    for (buf, logical_pos) in specs {
        let phys_pos = logical_pos.to_f64().to_physical(scale);
        if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            phys_pos,
            buf,
            None,
            None,
            None,
            Kind::Unspecified,
        ) {
            elems.push(elem);
        }
    }
    elems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_matches_unity_left_buttons_and_edges() {
        let loc = Point::from((100, 100));
        let size = Size::from((600, 400));

        assert_eq!(hit_test(loc, size, Point::from((116.0, 86.0))), Some(DecoHit::Close));
        assert_eq!(hit_test(loc, size, Point::from((136.0, 86.0))), Some(DecoHit::Minimize));
        assert_eq!(hit_test(loc, size, Point::from((156.0, 86.0))), Some(DecoHit::Maximize));
        assert_eq!(hit_test(loc, size, Point::from((350.0, 86.0))), Some(DecoHit::Titlebar));
        assert_eq!(hit_test(loc, size, Point::from((300.0, 250.0))), None);
        assert_eq!(
            hit_test(loc, size, Point::from((98.0, 71.0))),
            Some(DecoHit::Resize(ResizeEdge::TOP_LEFT))
        );
        assert_eq!(
            hit_test(loc, size, Point::from((702.0, 502.0))),
            Some(DecoHit::Resize(ResizeEdge::BOTTOM_RIGHT))
        );
        assert_eq!(
            hit_test(loc, size, Point::from((702.0, 250.0))),
            Some(DecoHit::Resize(ResizeEdge::RIGHT))
        );
    }

    #[test]
    fn rasterize_titlebar_paints_orange_active_close_button_and_utf8_title() {
        let pixels = rasterize_titlebar(400, true, "Unity 7 — Türkçe Başlık", &[], None);
        assert_eq!(pixels.len(), (400 * TITLEBAR_HEIGHT * 4) as usize);
        let idx = ((BTN_Y - 4) as usize * 400 + BTN_CLOSE_X as usize) * 4;
        let (r, g, b, a) = (pixels[idx], pixels[idx + 1], pixels[idx + 2], pixels[idx + 3]);
        assert_eq!(a, 255);
        assert!(r > 200 && g < 120 && b < 70, "expected Unity orange, got ({r},{g},{b})");
        if load_title_font().is_some() {
            let mut text_pixels = 0usize;
            for y in 4..(TITLEBAR_HEIGHT - 4) {
                for x in TITLE_LEFT_X..280 {
                    let i = (y as usize * 400 + x as usize) * 4;
                    if pixels[i] > 140 && pixels[i + 1] > 140 && pixels[i + 2] > 130 {
                        text_pixels += 1;
                    }
                }
            }
            assert!(text_pixels > 40, "expected bright titlebar glyph pixels, got {text_pixels}");
        }
    }

    #[test]
    fn narrow_titlebar_has_no_invisible_controls() {
        let hit = hit_test((0, 30).into(), (50, 100).into(), (15.0, 16.0).into());
        assert_eq!(hit, Some(DecoHit::Titlebar));
    }

    #[test]
    fn atlas_selects_active_inactive_hover_and_pressed_rows() {
        let mut atlas = vec![0; ATLAS_BYTES];
        for (row, pixels) in atlas.chunks_mut(ICON * ICON * 3 * 4).enumerate() {
            for pixel in pixels.chunks_mut(4) {
                pixel.copy_from_slice(&[0, 0, row as u8, 255]);
            }
        }
        for active in [true, false] {
            let base = if active { 0 } else { 3 };
            for (offset, state) in [None, Some((DecoHit::Close, false)), Some((DecoHit::Close, true))].into_iter().enumerate() {
                let pixels = rasterize_titlebar(200, active, "", &atlas, state);
                let red = |x| pixels[((BTN_Y * 200 + x) * 4) as usize];
                assert_eq!(red(BTN_CLOSE_X), base + offset as u8);
                assert_eq!(red(BTN_MIN_X), base);
            }
        }
    }
}
