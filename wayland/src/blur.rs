// SPDX-License-Identifier: GPL-3.0-or-later
//! 100% zero-copy GPU Dual-Kawase blur engine for Unity 7 Wayland.
//!
//! Renders desktop scene elements directly into an offscreen `GlesTexture`, runs
//! symmetric Dual-Kawase downsample/upsample passes using custom GLES 2.0 texture
//! shaders (`GlesRenderer::compile_custom_texture_shader`), and returns a GPU-resident
//! `GlesTexture` with zero `glReadPixels` calls and zero CPU copies.

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{texture::TextureRenderElement, Id, Kind, RenderElement},
            gles::{
                element::TextureShaderElement, ffi, GlesError, GlesRenderer, GlesTexProgram,
                GlesTexture, Uniform, UniformName, UniformType,
            },
            utils::{draw_render_elements, CommitCounter},
            Bind, Color32F, ContextId, Frame, Offscreen, Renderer, Texture, TextureFilter,
        },
    },
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

/// Minimum number of Dual-Kawase pyramid levels.
pub const MIN_BLUR_PASSES: usize = 1;
/// Maximum number of Dual-Kawase pyramid levels.
pub const MAX_BLUR_PASSES: usize = 4;
/// Default number of Dual-Kawase pyramid levels (Unity 7 frosted-glass parity).
pub const DEFAULT_BLUR_PASSES: usize = 3;
/// Default Kawase tap offset multiplier.
pub const DEFAULT_BLUR_OFFSET: f32 = 1.0;

/// 5-tap Dual-Kawase downsample fragment shader (GLES 2.0 / `#version 100`).
///
/// Matches Smithay 0.7.1's `compile_custom_texture_shader` contract:
/// `//_DEFINES_` placeholder, `EXTERNAL` / `NO_ALPHA` / `DEBUG_FLAGS` variants,
/// `v_coords`, `tex`, `alpha`, `tint`, plus custom uniforms `halfpixel` and `offset`.
pub const KAWASE_DOWN_FRAG: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;

#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(tex, clamp(v_coords, vec2(0.0), vec2(1.0))) * 4.0;
    sum += texture2D(tex, clamp(v_coords - o, vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + o, vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + vec2(o.x, -o.y), vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords - vec2(o.x, -o.y), vec2(0.0), vec2(1.0)));
    vec4 color = sum / 8.0;

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// 8-tap Dual-Kawase upsample fragment shader (GLES 2.0 / `#version 100`).
///
/// Matches Smithay 0.7.1's `compile_custom_texture_shader` contract:
/// `//_DEFINES_` placeholder, `EXTERNAL` / `NO_ALPHA` / `DEBUG_FLAGS` variants,
/// `v_coords`, `tex`, `alpha`, `tint`, plus custom uniforms `halfpixel` and `offset`.
pub const KAWASE_UP_FRAG: &str = r#"#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

precision mediump float;

#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(tex, clamp(v_coords + vec2(-o.x * 2.0, 0.0), vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + vec2(-o.x, o.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture2D(tex, clamp(v_coords + vec2(0.0, o.y * 2.0), vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + vec2(o.x, o.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture2D(tex, clamp(v_coords + vec2(o.x * 2.0, 0.0), vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + vec2(o.x, -o.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture2D(tex, clamp(v_coords + vec2(0.0, -o.y * 2.0), vec2(0.0), vec2(1.0)));
    sum += texture2D(tex, clamp(v_coords + vec2(-o.x, -o.y), vec2(0.0), vec2(1.0))) * 2.0;
    vec4 color = sum / 12.0;

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0) * alpha;
#else
    color = color * alpha;
#endif

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// Compute the Dual-Kawase mip pyramid dimensions for `passes` downsample levels
/// starting from `base`.
///
/// Each level halves the previous width and height (floored, clamped to at least 1×1).
/// Returns an empty vector when `base` has non-positive dimensions or `passes == 0`.
/// Levels above [`MAX_BLUR_PASSES`] are capped at [`MAX_BLUR_PASSES`].
pub fn kawase_mip_sizes(base: Size<i32, Physical>, passes: usize) -> Vec<Size<i32, Physical>> {
    if base.w <= 0 || base.h <= 0 || passes == 0 {
        return Vec::new();
    }
    let count = passes.min(MAX_BLUR_PASSES);
    let mut sizes = Vec::with_capacity(count);
    let mut w = base.w;
    let mut h = base.h;
    for _ in 0..count {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        sizes.push(Size::from((w, h)));
    }
    sizes
}

/// Pure region-cropping geometry computed for [`BlurPipeline::blurred_region_element`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct RegionCrop {
    location: Point<f64, Physical>,
    src: Rectangle<f64, Logical>,
    dst_logical_size: Size<i32, Logical>,
}

fn compute_region_crop(
    blurred_size: Size<i32, BufferCoord>,
    output_size: Size<i32, Physical>,
    region_logical: Rectangle<i32, Logical>,
    scale: Scale<f64>,
) -> RegionCrop {
    if output_size.w <= 0
        || output_size.h <= 0
        || blurred_size.w <= 0
        || blurred_size.h <= 0
        || region_logical.size.w <= 0
        || region_logical.size.h <= 0
        || scale.x <= 0.0
        || scale.y <= 0.0
    {
        return RegionCrop {
            location: Point::from((0.0, 0.0)),
            src: Rectangle::from_size(Size::from((0.0, 0.0))),
            dst_logical_size: Size::from((0, 0)),
        };
    }

    let out_w = output_size.w as f64;
    let out_h = output_size.h as f64;

    let raw_x0 = region_logical.loc.x as f64 * scale.x;
    let raw_y0 = region_logical.loc.y as f64 * scale.y;
    let raw_x1 = (region_logical.loc.x + region_logical.size.w) as f64 * scale.x;
    let raw_y1 = (region_logical.loc.y + region_logical.size.h) as f64 * scale.y;

    let x0 = raw_x0.clamp(0.0, out_w);
    let y0 = raw_y0.clamp(0.0, out_h);
    let x1 = raw_x1.clamp(0.0, out_w);
    let y1 = raw_y1.clamp(0.0, out_h);

    let phys_w = (x1 - x0).max(0.0);
    let phys_h = (y1 - y0).max(0.0);
    if phys_w <= 0.0 || phys_h <= 0.0 {
        return RegionCrop {
            location: Point::from((0.0, 0.0)),
            src: Rectangle::from_size(Size::from((0.0, 0.0))),
            dst_logical_size: Size::from((0, 0)),
        };
    }

    let tex_scale_x = blurred_size.w as f64 / out_w;
    let tex_scale_y = blurred_size.h as f64 / out_h;
    let src = Rectangle::new(
        Point::from((x0 * tex_scale_x, y0 * tex_scale_y)),
        Size::from((phys_w * tex_scale_x, phys_h * tex_scale_y)),
    );

    let clipped = raw_x0 < 0.0 || raw_y0 < 0.0 || raw_x1 > out_w || raw_y1 > out_h;
    let dst_logical_size = if clipped {
        Size::from((
            (phys_w / scale.x).round().max(1.0) as i32,
            (phys_h / scale.y).round().max(1.0) as i32,
        ))
    } else {
        region_logical.size
    };

    RegionCrop {
        location: Point::from((x0, y0)),
        src,
        dst_logical_size,
    }
}

// Preserve the original pixel grid and enough neighboring samples for every
// mip level. When only the launcher is translucent we need just a left strip.
pub fn capture_size(
    output: Size<i32, Physical>,
    scale: Scale<f64>,
    layers: &[crate::shell::ShellLayer],
) -> Option<Size<i32, Physical>> {
    let right = layers.iter().filter(|(_, _, blur)| *blur)
        .map(|(rect, _, _)| rect.loc.x + rect.size.w).max()?;
    let step = 1 << DEFAULT_BLUR_PASSES;
    let width = (right as f64 * scale.x).ceil() as i32;
    let padded = ((width + step - 1) / step + 8) * step;
    Some((padded.min(output.w), output.h).into())
}

#[derive(Debug, PartialEq)]
struct SceneElement {
    id: Id,
    commit: CommitCounter,
    geometry: Rectangle<i32, Physical>,
    source: Rectangle<f64, BufferCoord>,
    transform: Transform,
    alpha: f32,
}

#[derive(Debug, PartialEq)]
struct Scene {
    elements: Vec<SceneElement>,
    clear: [f32; 4],
    scale: Scale<f64>,
}

/// GPU-resident Dual-Kawase blur pipeline backed by Smithay's [`GlesRenderer`].
///
/// Shaders and scratch offscreen `GlesTexture`s are allocated lazily and reused across
/// frames as long as output size, pass count, and GL context remain unchanged.
#[derive(Debug, Default)]
pub struct BlurPipeline {
    previous: Option<Scene>,
    down_prog: Option<GlesTexProgram>,
    up_prog: Option<GlesTexProgram>,
    scene_tex: Option<GlesTexture>,
    mip_textures: Vec<GlesTexture>,
    cached_size: Option<Size<i32, Physical>>,
    cached_passes: usize,
    output_blur_tex: Option<GlesTexture>,
    context_id: Option<ContextId<GlesTexture>>,
}

#[allow(dead_code)]
impl BlurPipeline {
    /// Create an empty blur pipeline. Shaders and offscreen textures are allocated lazily
    /// on the first [`BlurPipeline::blur_elements`] call.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the most recently produced GPU-resident blurred texture, if any.
    pub fn last_blur(&self) -> Option<&GlesTexture> {
        self.output_blur_tex.as_ref()
    }

    /// Returns the cached output dimensions corresponding to [`BlurPipeline::last_blur`].
    pub fn cached_size(&self) -> Option<Size<i32, Physical>> {
        self.cached_size
    }

    /// Drops cached offscreen textures so they will be reallocated on the next blur pass.
    pub fn invalidate(&mut self) {
        self.previous = None;
        self.scene_tex = None;
        self.mip_textures.clear();
        self.output_blur_tex = None;
        self.cached_size = None;
        self.cached_passes = 0;
    }

    /// Renders `elements` into an offscreen GPU texture and executes `passes` (clamped to
    /// `1..=4`) Dual-Kawase downsample + upsample passes entirely on the GPU.
    ///
    /// Uses logical-to-physical scale `1.0` when evaluating element geometries; for HiDPI
    /// outputs with fractional or integer scaling, prefer [`BlurPipeline::blur_elements_scaled`].
    pub fn blur_elements<E>(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
        elements: &[E],
        clear_color: [f32; 4],
        passes: usize,
    ) -> Option<GlesTexture>
    where
        E: RenderElement<GlesRenderer>,
    {
        self.blur_elements_scaled(renderer, size, 1.0, elements, clear_color, passes)
    }

    /// Renders `elements` at the specified `scale` into an offscreen GPU texture and runs
    /// `passes` (clamped to `1..=4`) Dual-Kawase downsample + upsample passes on the GPU.
    ///
    /// Returns a cloned handle to the GPU-resident blurred [`GlesTexture`] with zero
    /// `glReadPixels` calls and zero CPU pixel copies.
    pub fn blur_elements_scaled<E>(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
        scale: impl Into<Scale<f64>>,
        elements: &[E],
        clear_color: [f32; 4],
        passes: usize,
    ) -> Option<GlesTexture>
    where
        E: RenderElement<GlesRenderer>,
    {
        if size.w <= 0 || size.h <= 0 {
            return None;
        }
        let passes = passes.clamp(MIN_BLUR_PASSES, MAX_BLUR_PASSES);
        let scale: Scale<f64> = scale.into();

        if let Err(err) = self.ensure_resources(renderer, size, passes) {
            eprintln!("unity-wayland: GPU blur resource setup failed: {err}");
            return None;
        }

        let bounds = Rectangle::from_size(size);
        let scene = Scene {
            clear: clear_color,
            scale,
            elements: elements.iter().filter_map(|element| {
                let geometry = element.geometry(scale);
                geometry.overlaps(bounds).then(|| SceneElement {
                    id: element.id().clone(),
                    commit: element.current_commit(),
                    geometry,
                    source: element.src(),
                    transform: element.transform(),
                    alpha: element.alpha(),
                })
            }).collect(),
        };
        if self.previous.as_ref() == Some(&scene) {
            return self.output_blur_tex.clone();
        }
        // Never reuse a partially rendered texture after a failed pass.
        self.previous = None;

        let context_id = renderer.context_id();
        let down_prog = self.down_prog.clone()?;
        let up_prog = self.up_prog.clone()?;

        // Dual-Kawase requires linear filtering for bilinear tap averaging.
        let _ = renderer.downscale_filter(TextureFilter::Linear);
        let _ = renderer.upscale_filter(TextureFilter::Linear);

        // 1. Render scene elements into offscreen full-resolution `scene_tex`.
        {
            let scene_tex = self.scene_tex.as_mut()?;
            let full_rect = Rectangle::from_size(size);
            if let Err(err) = render_scene_into(renderer, scene_tex, size, scale, elements, clear_color, full_rect) {
                eprintln!("unity-wayland: GPU blur scene capture failed: {err}");
                return None;
            }
        }

        // 2. Downsample pyramid: scene_tex -> mip[0] -> mip[1] -> ... -> mip[passes - 1].
        let mip_sizes = kawase_mip_sizes(size, passes);
        for (i, &dst_size) in mip_sizes.iter().enumerate() {
            let src_tex = if i == 0 {
                self.scene_tex.as_ref()?.clone()
            } else {
                self.mip_textures[i - 1].clone()
            };
            let dst_tex = &mut self.mip_textures[i];
            let halfpixel = (
                0.5 / dst_size.w.max(1) as f32,
                0.5 / dst_size.h.max(1) as f32,
            );
            if let Err(err) = run_kawase_pass(
                renderer,
                context_id.clone(),
                src_tex,
                dst_tex,
                dst_size,
                &down_prog,
                halfpixel,
                DEFAULT_BLUR_OFFSET,
            ) {
                eprintln!("unity-wayland: GPU blur downsample pass {i} failed: {err}");
                return None;
            }
        }

        // 3. Upsample pyramid: mip[passes - 1] -> ... -> mip[0] -> output_blur_tex.
        for i in (0..passes).rev() {
            let src_tex = self.mip_textures[i].clone();
            let src_size = src_tex.size();
            let halfpixel = (
                0.5 / src_size.w.max(1) as f32,
                0.5 / src_size.h.max(1) as f32,
            );
            let (dst_tex, dst_size) = if i == 0 {
                (self.output_blur_tex.as_mut()?, size)
            } else {
                (&mut self.mip_textures[i - 1], mip_sizes[i - 1])
            };
            if let Err(err) = run_kawase_pass(
                renderer,
                context_id.clone(),
                src_tex,
                dst_tex,
                dst_size,
                &up_prog,
                halfpixel,
                DEFAULT_BLUR_OFFSET,
            ) {
                eprintln!("unity-wayland: GPU blur upsample pass {i} failed: {err}");
                return None;
            }
        }

        self.previous = Some(scene);
        let _ = renderer.cleanup_texture_cache();
        self.output_blur_tex.clone()
    }

    /// Creates a [`TextureRenderElement<GlesTexture>`] sampling the exact sub-rectangle of
    /// `blurred` aligned to `region_logical` on an output of `output_size` at `scale`.
    ///
    /// Uses `renderer.context_id()` so Smithay's [`TextureRenderElement`] context guard
    /// always accepts the element during composition.
    pub fn blurred_region_element(
        renderer: &GlesRenderer,
        blurred: &GlesTexture,
        output_size: Size<i32, Physical>,
        region_logical: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> TextureRenderElement<GlesTexture> {
        Self::blurred_region_element_with_context(
            renderer.context_id(),
            blurred,
            output_size,
            region_logical,
            scale,
        )
    }

    /// Same as [`BlurPipeline::blurred_region_element`], taking a pre-fetched [`ContextId`]
    /// for call sites where `renderer` is already borrowed.
    pub fn blurred_region_element_with_context(
        context_id: ContextId<GlesTexture>,
        blurred: &GlesTexture,
        output_size: Size<i32, Physical>,
        region_logical: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> TextureRenderElement<GlesTexture> {
        let crop = compute_region_crop(blurred.size(), output_size, region_logical, scale);
        TextureRenderElement::from_static_texture(
            Id::new(),
            context_id,
            crop.location,
            blurred.clone(),
            1,
            Transform::Normal,
            Some(1.0),
            Some(crop.src),
            Some(crop.dst_logical_size),
            None,
            Kind::Unspecified,
        )
    }

    /// Convenience method using the [`ContextId`] cached from the last
    /// [`BlurPipeline::blur_elements`] call on this pipeline.
    pub fn region_element(
        &self,
        blurred: &GlesTexture,
        output_size: Size<i32, Physical>,
        region_logical: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> Option<TextureRenderElement<GlesTexture>> {
        let context_id = self.context_id.clone()?;
        Some(Self::blurred_region_element_with_context(
            context_id,
            blurred,
            output_size,
            region_logical,
            scale,
        ))
    }

    fn ensure_resources(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
        passes: usize,
    ) -> Result<(), GlesError> {
        let current_ctx = renderer.context_id();
        if self.context_id.as_ref() != Some(&current_ctx) {
            self.down_prog = None;
            self.up_prog = None;
            self.invalidate();
            self.context_id = Some(current_ctx);
        }

        if self.down_prog.is_none() || self.up_prog.is_none() {
            let uniforms = [
                UniformName::new("halfpixel", UniformType::_2f),
                UniformName::new("offset", UniformType::_1f),
            ];
            let down = renderer.compile_custom_texture_shader(KAWASE_DOWN_FRAG, &uniforms)?;
            let up = renderer.compile_custom_texture_shader(KAWASE_UP_FRAG, &uniforms)?;
            self.down_prog = Some(down);
            self.up_prog = Some(up);
        }

        let need_buffers = self.cached_size != Some(size)
            || self.cached_passes != passes
            || self.scene_tex.is_none()
            || self.output_blur_tex.is_none()
            || self.mip_textures.len() != passes;

        if need_buffers {
            self.previous = None;
            self.scene_tex = Some(create_offscreen_texture(renderer, size)?);
            self.output_blur_tex = Some(create_offscreen_texture(renderer, size)?);
            let mip_sizes = kawase_mip_sizes(size, passes);
            let mut mips = Vec::with_capacity(mip_sizes.len());
            for mip_size in mip_sizes {
                mips.push(create_offscreen_texture(renderer, mip_size)?);
            }
            self.mip_textures = mips;
            self.cached_size = Some(size);
            self.cached_passes = passes;
        }

        Ok(())
    }
}

fn create_offscreen_texture(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
) -> Result<GlesTexture, GlesError> {
    let buf_size: Size<i32, BufferCoord> = (size.w, size.h).into();
    let tex = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
        renderer,
        Fourcc::Abgr8888,
        buf_size,
    )?;
    // Smithay's Offscreen::<GlesTexture>::create_buffer leaves wrap mode at GL_REPEAT;
    // force GL_CLAMP_TO_EDGE + GL_LINEAR so NPOT textures are complete on GLES 2.0 and
    // Dual-Kawase taps never wrap across opposite screen edges.
    let tex_id = tex.tex_id();
    let _ = renderer.with_context(|gl| unsafe {
        gl.BindTexture(ffi::TEXTURE_2D, tex_id);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
        gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
        gl.BindTexture(ffi::TEXTURE_2D, 0);
    });
    Ok(tex)
}

fn render_scene_into<E>(
    renderer: &mut GlesRenderer,
    scene_tex: &mut GlesTexture,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    elements: &[E],
    clear_color: [f32; 4],
    full_rect: Rectangle<i32, Physical>,
) -> Result<(), GlesError>
where
    E: RenderElement<GlesRenderer>,
{
    let mut target = <GlesRenderer as Bind<GlesTexture>>::bind(renderer, scene_tex)?;
    let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
    frame.clear(Color32F::from(clear_color), &[full_rect])?;
    draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, elements, &[full_rect])?;
    let _ = frame.finish()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_kawase_pass(
    renderer: &mut GlesRenderer,
    context_id: ContextId<GlesTexture>,
    src_tex: GlesTexture,
    dst_tex: &mut GlesTexture,
    dst_size: Size<i32, Physical>,
    program: &GlesTexProgram,
    halfpixel: (f32, f32),
    offset: f32,
) -> Result<(), GlesError> {
    let src_buf_size = src_tex.size();
    let src_rect: Rectangle<f64, Logical> = Rectangle::from_size(Size::from((
        src_buf_size.w as f64,
        src_buf_size.h as f64,
    )));
    let dst_logical: Size<i32, Logical> = Size::from((dst_size.w, dst_size.h));
    let dst_phys = Rectangle::from_size(dst_size);

    let tex_elem = TextureRenderElement::from_static_texture(
        Id::new(),
        context_id,
        Point::from((0.0, 0.0)),
        src_tex,
        1,
        Transform::Normal,
        Some(1.0),
        Some(src_rect),
        Some(dst_logical),
        None,
        Kind::Unspecified,
    );
    let shader_elem = TextureShaderElement::new(
        tex_elem,
        program.clone(),
        vec![
            Uniform::new("halfpixel", halfpixel),
            Uniform::new("offset", offset),
        ],
    );

    let mut target = <GlesRenderer as Bind<GlesTexture>>::bind(renderer, dst_tex)?;
    let mut frame = renderer.render(&mut target, dst_size, Transform::Normal)?;
    frame.clear(Color32F::TRANSPARENT, &[dst_phys])?;
    draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &[shader_elem], &[dst_phys])?;
    let _ = frame.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kawase_mip_sizes_standard_1080p() {
        let sizes = kawase_mip_sizes(Size::from((1920, 1080)), 3);
        assert_eq!(
            sizes,
            vec![
                Size::from((960, 540)),
                Size::from((480, 270)),
                Size::from((240, 135)),
            ]
        );
    }

    #[test]
    fn kawase_mip_sizes_clamps_to_max_and_min_1x1() {
        let capped = kawase_mip_sizes(Size::from((1280, 800)), 8);
        assert_eq!(capped.len(), MAX_BLUR_PASSES);
        assert_eq!(
            capped,
            vec![
                Size::from((640, 400)),
                Size::from((320, 200)),
                Size::from((160, 100)),
                Size::from((80, 50)),
            ]
        );

        let tiny = kawase_mip_sizes(Size::from((3, 1)), 4);
        assert_eq!(
            tiny,
            vec![
                Size::from((1, 1)),
                Size::from((1, 1)),
                Size::from((1, 1)),
                Size::from((1, 1)),
            ]
        );

        assert!(kawase_mip_sizes(Size::from((0, 800)), 3).is_empty());
        assert!(kawase_mip_sizes(Size::from((1280, 0)), 3).is_empty());
        assert!(kawase_mip_sizes(Size::from((1280, 800)), 0).is_empty());
    }

    #[test]
    fn kawase_shaders_satisfy_smithay_gles2_contract() {
        for (name, src, expected_taps, divisor) in [
            ("KAWASE_DOWN_FRAG", KAWASE_DOWN_FRAG, 5usize, "/ 8.0"),
            ("KAWASE_UP_FRAG", KAWASE_UP_FRAG, 8usize, "/ 12.0"),
        ] {
            assert!(
                src.starts_with("#version 100\n"),
                "{name} must start with #version 100"
            );
            assert!(
                src.contains("\n//_DEFINES_\n"),
                "{name} must contain //_DEFINES_ placeholder for Smithay variants"
            );
            assert!(
                src.contains("GL_OES_EGL_image_external"),
                "{name} must declare GL_OES_EGL_image_external for EXTERNAL variant"
            );
            assert!(
                src.contains("defined(EXTERNAL)")
                    && src.contains("defined(NO_ALPHA)")
                    && src.contains("defined(DEBUG_FLAGS)"),
                "{name} must support EXTERNAL, NO_ALPHA, and DEBUG_FLAGS variants"
            );
            assert!(
                src.contains("precision mediump float;"),
                "{name} must set fragment float precision for GLES 2.0"
            );
            assert!(
                src.contains("uniform vec2 halfpixel;")
                    && src.contains("uniform float offset;")
                    && src.contains("uniform float alpha;")
                    && src.contains("varying vec2 v_coords;")
                    && src.contains("gl_FragColor"),
                "{name} missing required uniforms/varying/output"
            );
            assert_eq!(
                src.matches("texture2D(tex,").count(),
                expected_taps,
                "{name} must have exactly {expected_taps} texture2D taps"
            );
            assert!(
                src.contains(divisor),
                "{name} must normalize tap sum with {divisor}"
            );
        }
    }

    #[test]
    fn region_crop_handles_hidpi_and_clipping() {
        // 150% HiDPI on 1920x1080 physical (1280x720 logical): Unity Launcher (0, 30, 66, 690)
        let crop = compute_region_crop(
            Size::from((1920, 1080)),
            Size::from((1920, 1080)),
            Rectangle::new(Point::from((0, 30)), Size::from((66, 690))),
            Scale::from(1.5),
        );
        assert_eq!(crop.location, Point::from((0.0, 45.0)));
        assert_eq!(
            crop.src,
            Rectangle::new(Point::from((0.0, 45.0)), Size::from((99.0, 1035.0)))
        );
        assert_eq!(crop.dst_logical_size, Size::from((66, 690)));

        // Partially off-screen region is clamped without stretching.
        let clipped = compute_region_crop(
            Size::from((1280, 800)),
            Size::from((1280, 800)),
            Rectangle::new(Point::from((-10, 0)), Size::from((66, 100))),
            Scale::from(1.0),
        );
        assert_eq!(clipped.location, Point::from((0.0, 0.0)));
        assert_eq!(
            clipped.src,
            Rectangle::new(Point::from((0.0, 0.0)), Size::from((56.0, 100.0)))
        );
        assert_eq!(clipped.dst_logical_size, Size::from((56, 100)));

        // Half-resolution blurred texture scales src proportionally.
        let half = compute_region_crop(
            Size::from((960, 540)),
            Size::from((1920, 1080)),
            Rectangle::new(Point::from((0, 0)), Size::from((1920, 30))),
            Scale::from(1.0),
        );
        assert_eq!(
            half.src,
            Rectangle::new(Point::from((0.0, 0.0)), Size::from((960.0, 15.0)))
        );
        assert_eq!(half.dst_logical_size, Size::from((1920, 30)));
    }
}
