// SPDX-License-Identifier: GPL-3.0-or-later
//! Unity 7 Spread (`Super+W` / Scale) and Expo (`Super+S` / 2×2 Workspace Grid) overviews.
//!
//! Renders live scaled window thumbnails via Smithay's `RescaleRenderElement` +
//! `RelocateRenderElement` + `CropRenderElement`, crisp Unity orange `#DD4814`
//! selection borders, soft drop shadows, and cached antialiased Ubuntu-font title pills.

use crate::{
    state::{Unity, WORKSPACE_COLS, WORKSPACE_ROWS},
    window_ext,
    winit::UnityRenderElement,
};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                surface::WaylandSurfaceRenderElement,
                utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
                AsRenderElements, Id, Kind,
            },
            gles::GlesRenderer,
            utils::CommitCounter,
            Color32F,
        },
    },
    desktop::Window,
    utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
};

/// Unity 7 authentic orange highlight (`#DD4814`).
const UNITY_ORANGE: [u8; 3] = [0xDD, 0x48, 0x14];
const BORDER_SELECTED: i32 = 3;
const BORDER_NORMAL: i32 = 1;
const PILL_HEIGHT: i32 = 26;
const EXPO_LABEL_HEIGHT: i32 = 24;
const SPREAD_OUTER_PAD: i32 = 28;
const SPREAD_CELL_GAP: i32 = 22;
const SPREAD_LABEL_RESERVE: i32 = PILL_HEIGHT + 12;
const EXPO_OUTER_PAD: i32 = 24;
const EXPO_GRID_GAP: i32 = 18;
const FALLBACK_WINDOW_SIZE: (i32, i32) = (640, 480);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewKind {
    Spread {
        all_workspaces: bool,
        group: Option<Vec<u64>>,
    },
    Expo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewState {
    pub kind: OverviewKind,
    pub selected_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDir {
    Left,
    Right,
    Up,
    Down,
    Next,
    Prev,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadTile {
    pub id: u64,
    pub cell: Rectangle<i32, Logical>,
    pub content: Rectangle<i32, Logical>,
    pub label_rect: Rectangle<i32, Logical>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoCell {
    pub col: u8,
    pub row: u8,
    pub rect: Rectangle<i32, Logical>,
    pub label_rect: Rectangle<i32, Logical>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PillKey {
    width: i32,
    height: i32,
    selected: bool,
    text: String,
}

static OVERVIEW_FONT: OnceLock<Option<FontArc>> = OnceLock::new();
static PILL_CACHE: OnceLock<Mutex<HashMap<PillKey, MemoryRenderBuffer>>> = OnceLock::new();

fn load_overview_font() -> Option<&'static FontArc> {
    OVERVIEW_FONT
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

fn rgba_premul(r: u8, g: u8, b: u8, a: f32) -> Color32F {
    let a = a.clamp(0.0, 1.0);
    Color32F::new(
        (r as f32 / 255.0) * a,
        (g as f32 / 255.0) * a,
        (b as f32 / 255.0) * a,
        a,
    )
}

fn solid_rect(rect: Rectangle<i32, Physical>, color: Color32F) -> Option<UnityRenderElement> {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return None;
    }
    Some(UnityRenderElement::from(SolidColorRenderElement::new(
        Id::new(),
        rect,
        CommitCounter::default(),
        color,
        Kind::Unspecified,
    )))
}

fn push_border(
    elements: &mut Vec<UnityRenderElement>,
    rect: Rectangle<i32, Logical>,
    thickness: i32,
    color: Color32F,
    scale: Scale<f64>,
) {
    let t = thickness.max(1);
    let strips = [
        // Top
        Rectangle::new(
            (rect.loc.x - t, rect.loc.y - t).into(),
            (rect.size.w + 2 * t, t).into(),
        ),
        // Bottom
        Rectangle::new(
            (rect.loc.x - t, rect.loc.y + rect.size.h).into(),
            (rect.size.w + 2 * t, t).into(),
        ),
        // Left
        Rectangle::new((rect.loc.x - t, rect.loc.y).into(), (t, rect.size.h).into()),
        // Right
        Rectangle::new(
            (rect.loc.x + rect.size.w, rect.loc.y).into(),
            (t, rect.size.h).into(),
        ),
    ];
    for strip in strips {
        if let Some(el) = solid_rect(strip.to_physical_precise_round(scale), color) {
            elements.push(el);
        }
    }
}

fn push_drop_shadow(
    elements: &mut Vec<UnityRenderElement>,
    rect: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) {
    // Two soft stepped shadow layers beneath each tile.
    let outer = Rectangle::new(
        (rect.loc.x - 4, rect.loc.y + 4).into(),
        (rect.size.w + 8, rect.size.h + 8).into(),
    );
    let inner = Rectangle::new(
        (rect.loc.x - 2, rect.loc.y + 2).into(),
        (rect.size.w + 4, rect.size.h + 4).into(),
    );
    if let Some(el) = solid_rect(inner.to_physical_precise_round(scale), rgba_premul(0, 0, 0, 0.34))
    {
        elements.push(el);
    }
    if let Some(el) = solid_rect(outer.to_physical_precise_round(scale), rgba_premul(0, 0, 0, 0.20))
    {
        elements.push(el);
    }
}

fn rect_contains(rect: Rectangle<i32, Logical>, pad: i32, pos: Point<f64, Logical>) -> bool {
    let left = (rect.loc.x - pad) as f64;
    let top = (rect.loc.y - pad) as f64;
    let right = (rect.loc.x + rect.size.w + pad) as f64;
    let bottom = (rect.loc.y + rect.size.h + pad) as f64;
    pos.x >= left && pos.x < right && pos.y >= top && pos.y < bottom
}

/// Compute a balanced aspect-ratio-preserving Spread grid inside `work_area`.
/// Returns `(cols, tiles)`.
pub fn compute_spread_layout(
    work_area: Rectangle<i32, Logical>,
    items: &[(u64, Size<i32, Logical>)],
) -> (usize, Vec<SpreadTile>) {
    let n = items.len();
    if n == 0 || work_area.size.w <= 0 || work_area.size.h <= 0 {
        return (0, Vec::new());
    }

    let pad_x = SPREAD_OUTER_PAD.min(work_area.size.w / 8);
    let pad_y = SPREAD_OUTER_PAD.min(work_area.size.h / 8);
    let inner_w = (work_area.size.w - 2 * pad_x).max(1);
    let inner_h = (work_area.size.h - 2 * pad_y).max(1);
    let gap = SPREAD_CELL_GAP.min((inner_w / 10).max(4)).min((inner_h / 10).max(4));

    let norm_sizes: Vec<Size<i32, Logical>> = items
        .iter()
        .map(|&(_, s)| {
            if s.w > 0 && s.h > 0 {
                s
            } else {
                Size::from(FALLBACK_WINDOW_SIZE)
            }
        })
        .collect();

    // Pick (cols, rows) that maximizes the minimum thumbnail scale factor across windows,
    // tie-breaking by total visible thumbnail area.
    let mut best_cols = 1usize;
    let mut best_rows = n;
    let mut best_score = (-1.0f64, -1.0f64);

    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let cell_w = (inner_w - gap * (cols as i32 - 1)) / cols as i32;
        let cell_h = (inner_h - gap * (rows as i32 - 1)) / rows as i32;
        if cell_w < 24 || cell_h < 24 {
            continue;
        }
        let thumb_w = (cell_w - 16).max(1) as f64;
        let thumb_h = (cell_h - SPREAD_LABEL_RESERVE - 12).max(1) as f64;
        let mut min_scale = f64::INFINITY;
        let mut total_area = 0.0f64;
        for s in &norm_sizes {
            let sc = (thumb_w / s.w as f64).min(thumb_h / s.h as f64).min(1.0);
            min_scale = min_scale.min(sc);
            total_area += (s.w as f64 * sc) * (s.h as f64 * sc);
        }
        let score = (min_scale, total_area);
        if score.0 > best_score.0 + 1e-6
            || ((score.0 - best_score.0).abs() <= 1e-6 && score.1 > best_score.1)
        {
            best_score = score;
            best_cols = cols;
            best_rows = rows;
        }
    }

    let cell_w = ((inner_w - gap * (best_cols as i32 - 1)) / best_cols as i32).max(1);
    let cell_h = ((inner_h - gap * (best_rows as i32 - 1)) / best_rows as i32).max(1);
    let total_grid_h = best_rows as i32 * cell_h + (best_rows as i32 - 1) * gap;
    let origin_y = work_area.loc.y + pad_y + ((inner_h - total_grid_h) / 2).max(0);

    let mut tiles = Vec::with_capacity(n);
    for (idx, (&(id, _), &win_size)) in items.iter().zip(norm_sizes.iter()).enumerate() {
        let row = idx / best_cols;
        let col = idx % best_cols;
        let row_items = if row == best_rows - 1 {
            n - row * best_cols
        } else {
            best_cols
        };
        let row_w = row_items as i32 * cell_w + (row_items as i32 - 1) * gap;
        let row_x = work_area.loc.x + pad_x + ((inner_w - row_w) / 2).max(0);

        let cell_x = row_x + col as i32 * (cell_w + gap);
        let cell_y = origin_y + row as i32 * (cell_h + gap);
        let cell = Rectangle::new((cell_x, cell_y).into(), (cell_w, cell_h).into());

        let thumb_max_w = (cell_w - 16).max(1);
        let thumb_max_h = (cell_h - SPREAD_LABEL_RESERVE - 12).max(1);
        let scale = (thumb_max_w as f64 / win_size.w as f64)
            .min(thumb_max_h as f64 / win_size.h as f64)
            .min(1.0);
        let content_w = ((win_size.w as f64 * scale).round() as i32).clamp(1, thumb_max_w);
        let content_h = ((win_size.h as f64 * scale).round() as i32).clamp(1, thumb_max_h);
        let content_x = cell_x + (cell_w - content_w) / 2;
        let content_y = cell_y + 6 + (thumb_max_h - content_h) / 2;
        let content = Rectangle::new((content_x, content_y).into(), (content_w, content_h).into());

        let label_w = content_w.max(150).min((cell_w - 8).max(1));
        let label_h = PILL_HEIGHT.min((cell_h - 4).max(1));
        let label_x = cell_x + (cell_w - label_w) / 2;
        let label_y = (content_y + content_h + 8).min(cell_y + cell_h - label_h);
        let label_rect = Rectangle::new((label_x, label_y).into(), (label_w, label_h).into());

        tiles.push(SpreadTile {
            id,
            cell,
            content,
            label_rect,
        });
    }

    (best_cols, tiles)
}

/// Hit-test a logical pointer coordinate against Spread tiles (thumbnails + title pills).
pub fn hit_test_spread(tiles: &[SpreadTile], pos: Point<f64, Logical>) -> Option<usize> {
    tiles.iter().position(|tile| {
        rect_contains(tile.content, BORDER_SELECTED + 4, pos)
            || rect_contains(tile.label_rect, 2, pos)
    })
}

/// Compute Unity 7's iconic `cols × rows` (2×2) Expo workspace grid inside `work_area`.
pub fn compute_expo_layout(
    work_area: Rectangle<i32, Logical>,
    output_size: Size<i32, Logical>,
    cols: u8,
    rows: u8,
) -> Vec<ExpoCell> {
    let cols_i = i32::from(cols.max(1));
    let rows_i = i32::from(rows.max(1));
    if work_area.size.w <= 0 || work_area.size.h <= 0 {
        return Vec::new();
    }
    let out_w = output_size.w.max(1) as f64;
    let out_h = output_size.h.max(1) as f64;

    let pad_x = EXPO_OUTER_PAD.min(work_area.size.w / 10);
    let pad_y = EXPO_OUTER_PAD.min(work_area.size.h / 10);
    let gap = EXPO_GRID_GAP
        .min((work_area.size.w / 20).max(4))
        .min((work_area.size.h / 20).max(4));
    let label_slot = EXPO_LABEL_HEIGHT + 6;

    let avail_w = ((work_area.size.w - 2 * pad_x - gap * (cols_i - 1)) / cols_i).max(1);
    let avail_h =
        ((work_area.size.h - 2 * pad_y - gap * (rows_i - 1)) / rows_i - label_slot).max(1);

    let scale = (avail_w as f64 / out_w).min(avail_h as f64 / out_h).min(1.0);
    let tile_w = ((out_w * scale).round() as i32).clamp(1, avail_w);
    let tile_h = ((out_h * scale).round() as i32).clamp(1, avail_h);

    let total_w = cols_i * tile_w + (cols_i - 1) * gap;
    let total_h = rows_i * (tile_h + label_slot) + (rows_i - 1) * gap;
    let origin_x = work_area.loc.x + ((work_area.size.w - total_w) / 2).max(0);
    let origin_y = work_area.loc.y + ((work_area.size.h - total_h) / 2).max(0);

    let mut cells = Vec::with_capacity((cols_i * rows_i) as usize);
    for r in 0..rows.max(1) {
        for c in 0..cols.max(1) {
            let x = origin_x + i32::from(c) * (tile_w + gap);
            let y = origin_y + i32::from(r) * (tile_h + label_slot + gap);
            let rect = Rectangle::new((x, y).into(), (tile_w, tile_h).into());
            let label_w = 132.min(tile_w).max(1);
            let label_x = x + (tile_w - label_w) / 2;
            let label_y = y + tile_h + 6;
            let label_rect =
                Rectangle::new((label_x, label_y).into(), (label_w, EXPO_LABEL_HEIGHT).into());
            cells.push(ExpoCell {
                col: c,
                row: r,
                rect,
                label_rect,
            });
        }
    }
    cells
}

/// Hit-test a logical pointer coordinate against Expo workspace cells.
pub fn hit_test_expo(cells: &[ExpoCell], pos: Point<f64, Logical>) -> Option<usize> {
    cells.iter().position(|cell| {
        rect_contains(cell.rect, BORDER_SELECTED + 3, pos)
            || rect_contains(cell.label_rect, 2, pos)
    })
}

/// Project a window's desktop geometry into a target Expo workspace cell.
pub fn project_window_to_expo_cell(
    win_loc: Point<i32, Logical>,
    win_size: Size<i32, Logical>,
    output_geo: Rectangle<i32, Logical>,
    cell_rect: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let out_w = output_geo.size.w.max(1) as f64;
    let out_h = output_geo.size.h.max(1) as f64;
    let sx = cell_rect.size.w as f64 / out_w;
    let sy = cell_rect.size.h as f64 / out_h;
    let x = cell_rect.loc.x + ((win_loc.x - output_geo.loc.x) as f64 * sx).round() as i32;
    let y = cell_rect.loc.y + ((win_loc.y - output_geo.loc.y) as f64 * sy).round() as i32;
    let w = ((win_size.w.max(1) as f64) * sx).round().max(1.0) as i32;
    let h = ((win_size.h.max(1) as f64) * sy).round().max(1.0) as i32;
    Rectangle::new((x, y).into(), (w, h).into())
}

pub fn navigate_spread(current: usize, count: usize, cols: usize, dir: NavDir) -> usize {
    if count == 0 {
        return 0;
    }
    let idx = current.min(count - 1);
    let cols = cols.max(1);
    match dir {
        NavDir::Left | NavDir::Prev => (idx + count - 1) % count,
        NavDir::Right | NavDir::Next => (idx + 1) % count,
        NavDir::Up => {
            if idx >= cols {
                idx - cols
            } else {
                // Jump to the bottom-most row in the same column (clamped to last item).
                let rows = count.div_ceil(cols);
                ((rows - 1) * cols + idx).min(count - 1)
            }
        }
        NavDir::Down => {
            if idx + cols < count {
                idx + cols
            } else {
                idx % cols
            }
        }
    }
}

pub fn navigate_expo(current: usize, cols: u8, rows: u8, dir: NavDir) -> usize {
    let cols = usize::from(cols.max(1));
    let rows = usize::from(rows.max(1));
    let total = cols * rows;
    let idx = current.min(total - 1);
    let c = idx % cols;
    let r = idx / cols;
    match dir {
        NavDir::Left => r * cols + (c + cols - 1) % cols,
        NavDir::Right => r * cols + (c + 1) % cols,
        NavDir::Up => ((r + rows - 1) % rows) * cols + c,
        NavDir::Down => ((r + 1) % rows) * cols + c,
        NavDir::Next => (idx + 1) % total,
        NavDir::Prev => (idx + total - 1) % total,
    }
}

/// Collect candidate application windows for Spread mode in MRU / stacking order.
pub fn spread_candidates(
    state: &Unity,
    all_workspaces: bool,
    group: Option<&[u64]>,
) -> Vec<Window> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let is_eligible = |w: &Window| -> bool {
        if Unity::is_shell_window(w) || window_ext::window_is_override_redirect(w) {
            return false;
        }
        let id = window_ext::window_id(w);
        if let Some(ids) = group {
            return ids.contains(&id);
        }
        all_workspaces || window_ext::window_workspace(w) == state.workspace
    };

    for w in state.space.elements().rev() {
        if is_eligible(w) && seen.insert(window_ext::window_id(w)) {
            out.push(w.clone());
        }
    }
    if all_workspaces || group.is_some() {
        for (w, _) in state.hidden_workspace_windows.iter().rev() {
            if is_eligible(w) && seen.insert(window_ext::window_id(w)) {
                out.push(w.clone());
            }
        }
    }
    for (w, _) in state.minimized_windows.iter().rev() {
        if is_eligible(w) && seen.insert(window_ext::window_id(w)) {
            out.push(w.clone());
        }
    }
    out
}

/// Collect visible (non-minimized) application windows belonging to workspace `(col, row)`
/// in front-to-back stacking order.
fn expo_workspace_windows(state: &Unity, col: u8, row: u8) -> Vec<(Window, Point<i32, Logical>)> {
    let target = (col, row);
    let mut out = Vec::new();
    if target == state.workspace {
        for w in state.space.elements().rev() {
            if Unity::is_shell_window(w) || window_ext::window_is_override_redirect(w) {
                continue;
            }
            let loc = state.space.element_location(w).unwrap_or_default();
            out.push((w.clone(), loc));
        }
    } else {
        for (w, loc) in state.hidden_workspace_windows.iter().rev() {
            if Unity::is_shell_window(w) || window_ext::window_is_override_redirect(w) {
                continue;
            }
            if window_ext::window_workspace(w) == target {
                out.push((w.clone(), *loc));
            }
        }
    }
    out
}

fn render_scaled_window(
    renderer: &mut GlesRenderer,
    window: &Window,
    dst_logical: Rectangle<i32, Logical>,
    clip_logical: Rectangle<i32, Logical>,
    scale: Scale<f64>,
    elements: &mut Vec<UnityRenderElement>,
) {
    let win_geo = window.geometry();
    if win_geo.size.w <= 0 || win_geo.size.h <= 0 || dst_logical.size.w <= 0 || dst_logical.size.h <= 0
    {
        return;
    }

    let dst_phys = dst_logical.to_physical_precise_round(scale);
    let clip_phys = clip_logical.to_physical_precise_round(scale);
    if dst_phys.size.w <= 0 || dst_phys.size.h <= 0 || clip_phys.size.w <= 0 || clip_phys.size.h <= 0
    {
        return;
    }

    let src_phys_w = (win_geo.size.w as f64 * scale.x).max(1.0);
    let src_phys_h = (win_geo.size.h as f64 * scale.y).max(1.0);
    let rescale = Scale::from((
        dst_phys.size.w as f64 / src_phys_w,
        dst_phys.size.h as f64 / src_phys_h,
    ));

    let render_loc =
        Point::<i32, Logical>::from((-win_geo.loc.x, -win_geo.loc.y)).to_physical_precise_round(scale);
    let raw: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        window.render_elements(renderer, render_loc, scale, 1.0);
    let origin = Point::<i32, Physical>::from((0, 0));

    for elem in raw {
        let scaled = RescaleRenderElement::from_element(elem, origin, rescale);
        let moved = RelocateRenderElement::from_element(scaled, dst_phys.loc, Relocate::Relative);
        if let Some(cropped) = CropRenderElement::from_element(moved, scale, clip_phys) {
            elements.push(UnityRenderElement::from(cropped));
        }
    }
}

fn blend_premul(buf: &mut [u8], stride: usize, x: i32, y: i32, rgb: [u8; 3], alpha: u8) {
    if x < 0 || y < 0 || alpha == 0 {
        return;
    }
    let idx = y as usize * stride + x as usize * 4;
    if idx + 4 > buf.len() {
        return;
    }
    let sa = alpha as f32 / 255.0;
    let da = buf[idx + 3] as f32 / 255.0;
    let inv = 1.0 - sa;
    let out_a = sa + da * inv;
    buf[idx] = ((rgb[0] as f32 * sa) + buf[idx] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 1] = ((rgb[1] as f32 * sa) + buf[idx + 1] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 2] = ((rgb[2] as f32 * sa) + buf[idx + 2] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    buf[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Rasterize a rounded dark Unity title pill with premultiplied ABGR8888 pixels and
/// antialiased centered Ubuntu text.
fn rasterize_pill(width: i32, height: i32, text: &str, selected: bool) -> MemoryRenderBuffer {
    let w = width.max(1);
    let h = height.max(1);
    let stride = (w as usize) * 4;
    let mut buf = vec![0u8; stride * (h as usize)];

    let radius = ((h / 2).min(10).min(w / 2)) as f32;
    let bg_rgb = if selected {
        [0x3b, 0x18, 0x2c]
    } else {
        [0x1e, 0x16, 0x1c]
    };
    let bg_alpha = if selected { 0.94f32 } else { 0.84f32 };
    let border_rgb = if selected {
        UNITY_ORANGE
    } else {
        [0x66, 0x5c, 0x62]
    };
    let border_alpha = if selected { 1.0f32 } else { 0.55f32 };

    // Rounded rectangle signed distance field for crisp antialiased corners.
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;
    let inner_w = (half_w - radius).max(0.0);
    let inner_h = (half_h - radius).max(0.0);

    for y in 0..h {
        let py = (y as f32 + 0.5 - half_h).abs() - inner_h;
        for x in 0..w {
            let px = (x as f32 + 0.5 - half_w).abs() - inner_w;
            let outside = (px.max(0.0).powi(2) + py.max(0.0).powi(2)).sqrt();
            let inside = px.max(py).min(0.0);
            let dist = outside + inside - radius;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let (rgb, base_a) = if dist > -1.3 {
                (border_rgb, border_alpha)
            } else {
                (bg_rgb, bg_alpha)
            };
            let a = (cov * base_a).clamp(0.0, 1.0);
            let idx = y as usize * stride + x as usize * 4;
            buf[idx] = (rgb[0] as f32 * a).round() as u8;
            buf[idx + 1] = (rgb[1] as f32 * a).round() as u8;
            buf[idx + 2] = (rgb[2] as f32 * a).round() as u8;
            buf[idx + 3] = (a * 255.0).round() as u8;
        }
    }

    if !text.is_empty() && w > 18 {
        if let Some(font) = load_overview_font() {
            let px_size = (h as f32 * 0.54).clamp(11.0, 14.5);
            let scale = PxScale::from(px_size);
            let scaled = font.as_scaled(scale);
            let max_text_w = (w - 18) as f32;
            let ellipsis_w = scaled.h_advance(font.glyph_id('…'));

            let mut chars = Vec::new();
            let mut total_w = 0.0f32;
            let mut prev_id = None;
            let mut truncated = false;
            for ch in text.chars() {
                let gid = font.glyph_id(ch);
                let kern = prev_id.map_or(0.0, |p| scaled.kern(p, gid));
                let adv = scaled.h_advance(gid);
                if total_w + kern + adv > max_text_w {
                    truncated = true;
                    break;
                }
                total_w += kern + adv;
                prev_id = Some(gid);
                chars.push(ch);
            }
            if truncated {
                while !chars.is_empty() && total_w + ellipsis_w > max_text_w {
                    if let Some(removed) = chars.pop() {
                        total_w = (total_w - scaled.h_advance(font.glyph_id(removed))).max(0.0);
                    }
                }
                chars.push('…');
                total_w += ellipsis_w;
            }

            let start_x = ((w as f32 - total_w) * 0.5).max(9.0);
            let baseline_y =
                ((h as f32 + scaled.ascent() + scaled.descent()) * 0.5).round();
            let fg = if selected {
                [0xff, 0xff, 0xff]
            } else {
                [0xe6, 0xe2, 0xdc]
            };

            let mut pen_x = start_x;
            let mut prev = None;
            for ch in chars {
                let gid = font.glyph_id(ch);
                if let Some(p) = prev {
                    pen_x += scaled.kern(p, gid);
                }
                let glyph = gid.with_scale_and_position(scale, ab_glyph::point(pen_x, baseline_y));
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
                        if px >= 6 && px < w - 6 && py >= 2 && py < h - 2 {
                            blend_premul(&mut buf, stride, px, py, fg, a);
                        }
                    });
                }
                pen_x += scaled.h_advance(gid);
                prev = Some(gid);
            }
        }
    }

    MemoryRenderBuffer::from_slice(&buf, Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None)
}

fn pill_element(
    renderer: &mut GlesRenderer,
    rect: Rectangle<i32, Logical>,
    text: &str,
    selected: bool,
    scale: Scale<f64>,
) -> Option<UnityRenderElement> {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return None;
    }
    let key = PillKey {
        width: rect.size.w,
        height: rect.size.h,
        selected,
        text: text.to_string(),
    };
    let cache = PILL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().ok()?;
    if guard.len() > 64 && !guard.contains_key(&key) {
        guard.clear();
    }
    let buffer = guard
        .entry(key)
        .or_insert_with(|| rasterize_pill(rect.size.w, rect.size.h, text, selected));
    let phys_pos = rect.loc.to_f64().to_physical(scale);
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        phys_pos,
        buffer,
        None,
        None,
        Some(rect.size),
        Kind::Unspecified,
    )
    .ok()
    .map(UnityRenderElement::from)
}

/// Render the currently active Unity 7 overview (Spread or Expo) in front-to-back order.
/// Returns an empty `Vec` if no overview is active.
pub fn render_overview(
    renderer: &mut GlesRenderer,
    state: &Unity,
    scale: Scale<f64>,
) -> Vec<UnityRenderElement> {
    let Some(ref overview) = state.overview else {
        return Vec::new();
    };
    let work_area = state.work_area();
    let mut elements = Vec::new();

    match &overview.kind {
        OverviewKind::Spread {
            all_workspaces,
            group,
        } => {
            let candidates = spread_candidates(state, *all_workspaces, group.as_deref());
            if candidates.is_empty() {
                let msg_w = 240.min(work_area.size.w.saturating_sub(24)).max(1);
                let msg_h = 34;
                let msg_rect = Rectangle::new(
                    (
                        work_area.loc.x + (work_area.size.w - msg_w) / 2,
                        work_area.loc.y + (work_area.size.h - msg_h) / 2,
                    )
                        .into(),
                    (msg_w, msg_h).into(),
                );
                if let Some(pill) = pill_element(renderer, msg_rect, "No open windows", false, scale)
                {
                    elements.push(pill);
                }
            } else {
                let items: Vec<(u64, Size<i32, Logical>)> = candidates
                    .iter()
                    .map(|w| (window_ext::window_id(w), w.geometry().size))
                    .collect();
                let (_, tiles) = compute_spread_layout(work_area, &items);
                let selected = overview.selected_index.min(tiles.len() - 1);

                // 1. Title pills (front-most).
                for (idx, (tile, win)) in tiles.iter().zip(candidates.iter()).enumerate() {
                    let mut title = window_ext::window_title(win);
                    if title.is_empty() {
                        title = window_ext::window_app_id(win);
                    }
                    if title.is_empty() {
                        title = "Window".to_string();
                    }
                    if let Some(pill) =
                        pill_element(renderer, tile.label_rect, &title, idx == selected, scale)
                    {
                        elements.push(pill);
                    }
                }

                // 2. Selection & window borders.
                for (idx, tile) in tiles.iter().enumerate() {
                    let is_sel = idx == selected;
                    let color = if is_sel {
                        rgba_premul(UNITY_ORANGE[0], UNITY_ORANGE[1], UNITY_ORANGE[2], 1.0)
                    } else {
                        rgba_premul(0xb0, 0xa4, 0xac, 0.45)
                    };
                    push_border(
                        &mut elements,
                        tile.content,
                        if is_sel { BORDER_SELECTED } else { BORDER_NORMAL },
                        color,
                        scale,
                    );
                }

                // 3. Live scaled window thumbnails.
                for (tile, win) in tiles.iter().zip(candidates.iter()) {
                    render_scaled_window(
                        renderer,
                        win,
                        tile.content,
                        tile.content,
                        scale,
                        &mut elements,
                    );
                }

                // 4. Subtle dark window backing + drop shadows.
                for tile in &tiles {
                    if let Some(backing) = solid_rect(
                        tile.content.to_physical_precise_round(scale),
                        rgba_premul(0x1c, 0x16, 0x1a, 0.85),
                    ) {
                        elements.push(backing);
                    }
                    push_drop_shadow(&mut elements, tile.content, scale);
                }
            }

            // 5. Aubergine glass backdrop tint over the work area.
            if let Some(backdrop) = solid_rect(
                work_area.to_physical_precise_round(scale),
                rgba_premul(28, 6, 22, 0.72),
            ) {
                elements.push(backdrop);
            }
        }
        OverviewKind::Expo => {
            let output_geo = state.output_geometry();
            let cells = compute_expo_layout(
                work_area,
                output_geo.size,
                WORKSPACE_COLS,
                WORKSPACE_ROWS,
            );
            let selected = overview.selected_index.min(cells.len().saturating_sub(1));

            // 1. Workspace labels (`Workspace 1`..`4`).
            for (idx, cell) in cells.iter().enumerate() {
                let label = format!("Workspace {}", idx + 1);
                if let Some(pill) =
                    pill_element(renderer, cell.label_rect, &label, idx == selected, scale)
                {
                    elements.push(pill);
                }
            }

            // 2. Active/selected borders around each workspace cell.
            for (idx, cell) in cells.iter().enumerate() {
                let is_sel = idx == selected;
                let is_current = (cell.col, cell.row) == state.workspace;
                let (thickness, color) = if is_sel {
                    (
                        BORDER_SELECTED,
                        rgba_premul(UNITY_ORANGE[0], UNITY_ORANGE[1], UNITY_ORANGE[2], 1.0),
                    )
                } else if is_current {
                    (2, rgba_premul(0xe8, 0x9b, 0x7c, 0.75))
                } else {
                    (BORDER_NORMAL, rgba_premul(0x9a, 0x8b, 0x94, 0.45))
                };
                push_border(&mut elements, cell.rect, thickness, color, scale);
            }

            // 3. Live scaled windows inside each workspace cell (front-to-back).
            for cell in &cells {
                let ws_windows = expo_workspace_windows(state, cell.col, cell.row);
                for (win, win_loc) in ws_windows {
                    let win_size = win.geometry().size;
                    if win_size.w <= 0 || win_size.h <= 0 {
                        continue;
                    }
                    let projected =
                        project_window_to_expo_cell(win_loc, win_size, output_geo, cell.rect);
                    render_scaled_window(
                        renderer,
                        &win,
                        projected,
                        cell.rect,
                        scale,
                        &mut elements,
                    );
                }
            }

            // 4. Workspace tile wallpaper / Aubergine background + drop shadow.
            for (idx, cell) in cells.iter().enumerate() {
                let is_sel = idx == selected;
                // Dim unselected workspace tiles slightly so the highlighted cell pops.
                if !is_sel {
                    if let Some(dim) = solid_rect(
                        cell.rect.to_physical_precise_round(scale),
                        rgba_premul(18, 4, 14, 0.28),
                    ) {
                        elements.push(dim);
                    }
                }
                if let Some(ref wallpaper) = state.wallpaper {
                    let phys_pos = cell.rect.loc.to_f64().to_physical(scale);
                    if let Ok(bg) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        phys_pos,
                        wallpaper,
                        None,
                        None,
                        Some(cell.rect.size),
                        Kind::Unspecified,
                    ) {
                        elements.push(UnityRenderElement::from(bg));
                    }
                } else {
                    let tile_color = if is_sel {
                        rgba_premul(62, 16, 48, 0.96)
                    } else {
                        rgba_premul(44, 12, 35, 0.92)
                    };
                    if let Some(bg) =
                        solid_rect(cell.rect.to_physical_precise_round(scale), tile_color)
                    {
                        elements.push(bg);
                    }
                }
                push_drop_shadow(&mut elements, cell.rect, scale);
            }

            // 5. Dark Aubergine Expo backdrop across the work area.
            if let Some(backdrop) = solid_rect(
                work_area.to_physical_precise_round(scale),
                rgba_premul(22, 5, 17, 0.88),
            ) {
                elements.push(backdrop);
            }
        }
    }

    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_inside(outer: Rectangle<i32, Logical>, inner: Rectangle<i32, Logical>) -> bool {
        inner.loc.x >= outer.loc.x
            && inner.loc.y >= outer.loc.y
            && inner.loc.x + inner.size.w <= outer.loc.x + outer.size.w
            && inner.loc.y + inner.size.h <= outer.loc.y + outer.size.h
    }

    fn rects_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> bool {
        a.loc.x < b.loc.x + b.size.w
            && a.loc.x + a.size.w > b.loc.x
            && a.loc.y < b.loc.y + b.size.h
            && a.loc.y + a.size.h > b.loc.y
    }

    #[test]
    fn spread_layout_preserves_aspect_ratio_avoids_overlap_and_hit_tests() {
        // 1920x1080 display with Unity 30px top panel and 64px left launcher.
        let wa = Rectangle::new((64, 30).into(), (1856, 1050).into());
        let items = vec![
            (1, Size::from((1200, 800))),
            (2, Size::from((600, 900))),
            (3, Size::from((1600, 900))),
            (4, Size::from((800, 600))),
            (5, Size::from((400, 300))),
        ];
        let (cols, tiles) = compute_spread_layout(wa, &items);
        assert!(cols >= 2 && cols <= 3, "expected balanced columns, got {cols}");
        assert_eq!(tiles.len(), 5);

        for (i, tile) in tiles.iter().enumerate() {
            assert!(rect_inside(wa, tile.cell), "tile {i} cell outside work area");
            assert!(rect_inside(tile.cell, tile.content), "tile {i} content outside cell");
            assert!(rect_inside(tile.cell, tile.label_rect), "tile {i} label outside cell");

            // Aspect ratio preserved (within rounding error).
            let orig = items[i].1;
            let orig_aspect = orig.w as f64 / orig.h as f64;
            let scaled_aspect = tile.content.size.w as f64 / tile.content.size.h as f64;
            assert!(
                (orig_aspect - scaled_aspect).abs() < 0.03,
                "tile {i} aspect mismatch: {orig_aspect} vs {scaled_aspect}"
            );
            // Small windows should not be upscaled past 1:1.
            assert!(tile.content.size.w <= orig.w && tile.content.size.h <= orig.h);

            // Center of thumbnail and center of label must hit-test to `i`.
            let center = Point::from((
                tile.content.loc.x as f64 + tile.content.size.w as f64 * 0.5,
                tile.content.loc.y as f64 + tile.content.size.h as f64 * 0.5,
            ));
            assert_eq!(hit_test_spread(&tiles, center), Some(i));

            let label_center = Point::from((
                tile.label_rect.loc.x as f64 + tile.label_rect.size.w as f64 * 0.5,
                tile.label_rect.loc.y as f64 + tile.label_rect.size.h as f64 * 0.5,
            ));
            assert_eq!(hit_test_spread(&tiles, label_center), Some(i));

            // No two tiles overlap.
            for (j, other) in tiles.iter().enumerate() {
                if i != j {
                    assert!(!rects_overlap(tile.cell, other.cell), "tiles {i} and {j} overlap");
                }
            }
        }

        // Corner margin inside work area outside tiles returns None.
        assert_eq!(hit_test_spread(&tiles, Point::from((66.0, 32.0))), None);
    }

    #[test]
    fn spread_layout_empty_returns_empty() {
        let wa = Rectangle::new((64, 30).into(), (1216, 770).into());
        let (cols, tiles) = compute_spread_layout(wa, &[]);
        assert_eq!(cols, 0);
        assert!(tiles.is_empty());
    }

    #[test]
    fn expo_2x2_grid_preserves_output_aspect_and_hit_tests() {
        let output = Size::from((1920, 1080));
        let wa = Rectangle::new((64, 30).into(), (1856, 1050).into());
        let cells = compute_expo_layout(wa, output, WORKSPACE_COLS, WORKSPACE_ROWS);
        assert_eq!(cells.len(), 4);

        let expected_coords = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let out_aspect = output.w as f64 / output.h as f64;
        for (idx, cell) in cells.iter().enumerate() {
            assert_eq!((cell.col, cell.row), expected_coords[idx]);
            assert!(rect_inside(wa, cell.rect), "cell {idx} outside work area");
            assert!(rect_inside(wa, cell.label_rect), "label {idx} outside work area");
            let cell_aspect = cell.rect.size.w as f64 / cell.rect.size.h as f64;
            assert!(
                (out_aspect - cell_aspect).abs() < 0.02,
                "cell {idx} aspect mismatch: {out_aspect} vs {cell_aspect}"
            );
            let center = Point::from((
                cell.rect.loc.x as f64 + cell.rect.size.w as f64 * 0.5,
                cell.rect.loc.y as f64 + cell.rect.size.h as f64 * 0.5,
            ));
            assert_eq!(hit_test_expo(&cells, center), Some(idx));
            for (j, other) in cells.iter().enumerate() {
                if idx != j {
                    assert!(!rects_overlap(cell.rect, other.rect), "cells {idx} and {j} overlap");
                }
            }
        }

        // Top-right cell is to the right of top-left; bottom-left is below top-left.
        assert!(cells[1].rect.loc.x > cells[0].rect.loc.x + cells[0].rect.size.w);
        assert!(cells[2].rect.loc.y > cells[0].rect.loc.y + cells[0].rect.size.h);

        // Background corner outside cells returns None.
        assert_eq!(hit_test_expo(&cells, Point::from((65.0, 31.0))), None);
    }

    #[test]
    fn expo_and_spread_keyboard_navigation_wraps_cleanly() {
        // 2x2 Expo grid:
        // [0] [1]
        // [2] [3]
        assert_eq!(navigate_expo(0, 2, 2, NavDir::Right), 1);
        assert_eq!(navigate_expo(1, 2, 2, NavDir::Right), 0);
        assert_eq!(navigate_expo(0, 2, 2, NavDir::Down), 2);
        assert_eq!(navigate_expo(2, 2, 2, NavDir::Down), 0);
        assert_eq!(navigate_expo(0, 2, 2, NavDir::Up), 2);
        assert_eq!(navigate_expo(0, 2, 2, NavDir::Left), 1);
        assert_eq!(navigate_expo(3, 2, 2, NavDir::Next), 0);
        assert_eq!(navigate_expo(0, 2, 2, NavDir::Prev), 3);

        // Spread 5 items in 3 cols:
        // [0] [1] [2]
        // [3] [4]
        assert_eq!(navigate_spread(0, 5, 3, NavDir::Right), 1);
        assert_eq!(navigate_spread(4, 5, 3, NavDir::Right), 0);
        assert_eq!(navigate_spread(0, 5, 3, NavDir::Left), 4);
        assert_eq!(navigate_spread(1, 5, 3, NavDir::Down), 4);
        assert_eq!(navigate_spread(2, 5, 3, NavDir::Down), 2);
        assert_eq!(navigate_spread(4, 5, 3, NavDir::Up), 1);
        assert_eq!(navigate_spread(2, 5, 3, NavDir::Up), 4);
    }

    #[test]
    fn expo_window_projection_maps_proportional_coordinates() {
        let out_geo = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let cell = Rectangle::new((100, 50).into(), (480, 270).into()); // exact 1/4 scale
        let projected =
            project_window_to_expo_cell((192, 108).into(), (960, 540).into(), out_geo, cell);
        assert_eq!(projected.loc, Point::from((148, 77)));
        assert_eq!(projected.size, Size::from((240, 135)));
    }
}
