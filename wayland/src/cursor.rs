// SPDX-License-Identifier: GPL-3.0-or-later
//! Named DRM cursors. Winit delegates these to the host desktop.
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    input::pointer::CursorIcon,
    utils::{Logical, Point, Transform},
};
use std::{collections::HashMap, env, fs::File};
use xcursor::{parser::parse_xcursor_stream, CursorTheme};

pub struct Cursor {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: Point<f64, Logical>,
}

pub struct Cursors {
    theme: CursorTheme,
    size: u32,
    images: HashMap<CursorIcon, Cursor>,
}

impl Cursors {
    pub fn new() -> Self {
        let name = env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into());
        let size = env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24);
        Self {
            theme: CursorTheme::load(&name),
            size,
            images: HashMap::new(),
        }
    }

    pub fn get(&mut self, icon: CursorIcon) -> &Cursor {
        self.images.entry(icon).or_insert_with(|| {
            std::iter::once(icon.name())
                .chain(icon.alt_names().iter().copied())
                .chain(["left_ptr", "default"])
                .find_map(|name| {
                    let mut file = File::open(self.theme.load_icon(name)?).ok()?;
                    let image = parse_xcursor_stream(&mut file)
                        .ok()?
                        .into_iter()
                        .filter(|i| {
                            i.width > 0 && i.height > 0 && i.xhot < i.width && i.yhot < i.height
                        })
                        .min_by_key(|i| i.size.abs_diff(self.size))?;
                    // Xcursor stores premultiplied ARGB in little-endian byte order.
                    Some(Cursor {
                        buffer: MemoryRenderBuffer::from_slice(
                            &image.pixels_rgba,
                            Fourcc::Argb8888,
                            (image.width as i32, image.height as i32),
                            1,
                            Transform::Normal,
                            None,
                        ),
                        hotspot: (image.xhot as f64, image.yhot as f64).into(),
                    })
                })
                .unwrap_or_else(fallback_arrow)
        })
    }
}

fn fallback_arrow() -> Cursor {
    // Keep the pointer visible on minimal installations without an icon theme.
    let mut argb = [0u8; 16 * 24 * 4];
    for y in 0..20 {
        let end = if y <= 14 { y } else { 19 - y };
        for x in 0..=end {
            let offset = (16 * y + x) * 4;
            let value = if x == 0 || x == end || (y == 14 && x >= 5) {
                255
            } else {
                0
            };
            argb[offset..offset + 4].copy_from_slice(&[value, value, value, 255]);
        }
    }
    Cursor {
        buffer: MemoryRenderBuffer::from_slice(
            &argb,
            Fourcc::Argb8888,
            (16, 24),
            1,
            Transform::Normal,
            None,
        ),
        hotspot: Point::default(),
    }
}
