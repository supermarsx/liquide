//! Compositing effect implementations.
//!
//! Provides backdrop blur, box shadow, and inner glow effects using the
//! separable Gaussian blur engine from [`crate::blur`].

use liquide_compositor::effects::EffectParams;
use liquide_compositor::framebuffer::FrameBuffer;
use liquide_compositor::geometry::Rect;
use liquide_compositor::pixel::Color;

use crate::blend;
use crate::blur;

/// Trait for compositing effects.
///
/// Implementations should respect per-effect budgets from [`EffectParams`].
pub trait Effect {
    /// Render the effect into the frame buffer within the given region.
    fn render(&self, fb: &mut FrameBuffer, region: Rect, params: &EffectParams);

    /// Estimated cost in milliseconds for the given region size.
    fn estimated_cost_ms(&self, region: Rect) -> f64;
}

/// Backdrop blur effect (dual-pass separable Gaussian).
///
/// Extracts the region behind a glass surface, blurs it, and composites
/// a tint colour overlay. Respects `DegradationLevel` via `EffectParams`:
/// - blur_radius = 0 → skip blur entirely
/// - large blur_downsample → uses downsampled fast path
pub struct BackdropBlur;

impl BackdropBlur {
    /// Render a backdrop blur with a specific tint colour.
    pub fn render_with_tint(
        fb: &mut FrameBuffer,
        region: Rect,
        params: &EffectParams,
        tint: Color,
    ) {
        let radius = params.blur_radius;
        if radius == 0 {
            // Degradation disabled blur — just apply the tint overlay
            Self::apply_tint(fb, region, tint);
            return;
        }

        // Use the fast path for large radii
        if radius >= 8 {
            blur::blur_fast(fb, region, radius);
        } else {
            blur::blur_region(fb, region, radius);
        }

        // Apply tint overlay
        Self::apply_tint(fb, region, tint);
    }

    /// Apply a colour tint overlay with SrcOver blending.
    fn apply_tint(fb: &mut FrameBuffer, region: Rect, tint: Color) {
        if tint.is_transparent() {
            return;
        }

        let x0 = (region.x.max(0.0) as u32).min(fb.width);
        let y0 = (region.y.max(0.0) as u32).min(fb.height);
        let x1 = (region.right().ceil() as u32).min(fb.width);
        let y1 = (region.bottom().ceil() as u32).min(fb.height);

        let pm = tint.premultiply();
        for y in y0..y1 {
            for x in x0..x1 {
                let dst = fb.get_pixel(x, y);
                let result = blend::blend_src_over(dst, pm);
                fb.set_pixel(x, y, result);
            }
        }
    }
}

impl Effect for BackdropBlur {
    fn render(&self, fb: &mut FrameBuffer, region: Rect, params: &EffectParams) {
        // Default tint: white with low alpha
        let tint = Color::new(255, 255, 255, 40);
        BackdropBlur::render_with_tint(fb, region, params, tint);
    }

    fn estimated_cost_ms(&self, region: Rect) -> f64 {
        let area = (region.width * region.height) as f64;
        (area / (1920.0 * 1080.0)) * 4.0
    }
}

/// Box shadow effect.
///
/// Generates a rounded-rect alpha mask, blurs it, multiplies by the shadow
/// colour, and composites behind the surface with SrcOver.
pub struct BoxShadow;

/// Parameters for rendering a box shadow.
pub struct ShadowParams {
    /// The surface rectangle that casts the shadow.
    pub surface_rect: Rect,
    /// Corner radius of the shadow shape.
    pub corner_radius: f32,
    /// Spread distance in pixels.
    pub spread: f32,
    /// Blur radius in pixels.
    pub blur_radius: u32,
    /// Horizontal offset.
    pub offset_x: f32,
    /// Vertical offset.
    pub offset_y: f32,
    /// Shadow colour.
    pub shadow_color: Color,
}

/// Pre-rendered shadow mask ready for compositing.
///
/// Generated once per unique window bounds and cached by the renderer
/// to avoid recomputing the expensive SDF + blur every frame.
pub struct ShadowMask {
    /// BGRA premultiplied shadow pixels.
    pub pixels: Vec<u8>,
    /// Top-left X in framebuffer coordinates.
    pub x0: u32,
    /// Top-left Y in framebuffer coordinates.
    pub y0: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

// For a rounded rectangle the center columns have identical coverage for
// every row, and vice versa. Keep the edges and enough identical samples for
// the whole blur kernel; expand the repeated output only after convolution.
#[derive(Clone, Copy)]
struct ShadowAxis {
    representative: u32,
    omitted: u32,
}

impl ShadowAxis {
    fn new(origin: u32, length: u32, start: f32, end: f32, margin: f32, blur: u32) -> Self {
        let lo = ((start + margin).ceil() as u32)
            .saturating_sub(origin)
            .min(length);
        let hi = ((end - margin).floor() as u32)
            .saturating_sub(origin)
            .min(length);
        let first = lo.saturating_add(blur);
        let last = hi.saturating_sub(blur);
        let omitted = last.saturating_sub(first).saturating_sub(1);
        Self {
            representative: if omitted == 0 { length } else { first },
            omitted,
        }
    }

    fn source(self, compact: u32) -> u32 {
        if compact > self.representative {
            compact + self.omitted
        } else {
            compact
        }
    }

    fn compact(self, full: u32) -> u32 {
        if full <= self.representative {
            full
        } else {
            full.saturating_sub(self.omitted).max(self.representative)
        }
    }
}

fn shadow_texel(x: f32, y: f32, surface: &Rect, radius: f32, color: Color) -> [u8; 4] {
    let coverage = sdf_rounded_rect_coverage(x, y, surface, radius);
    let alpha = (color.a as f32 * coverage).round().clamp(0.0, 255.0) as u8;
    [
        ((color.b as u16 * alpha as u16 + 127) / 255) as u8,
        ((color.g as u16 * alpha as u16 + 127) / 255) as u8,
        ((color.r as u16 * alpha as u16 + 127) / 255) as u8,
        alpha,
    ]
}

#[derive(Clone, Copy)]
struct MaskRaster {
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
}

fn compact_shadow_pixels(
    raster: MaskRaster,
    surface: &Rect,
    corner: f32,
    blur: u32,
    color: Color,
) -> Option<Vec<u8>> {
    let MaskRaster {
        x0,
        y0,
        width,
        height,
    } = raster;
    let area = u64::from(width) * u64::from(height);
    if area < 65_536
        || !(1..=64).contains(&blur)
        || surface.width <= 0.0
        || surface.height <= 0.0
        || ![
            surface.x,
            surface.y,
            surface.right(),
            surface.bottom(),
            corner,
        ]
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 32_768.0)
    {
        return None;
    }
    // Two pixels of extra margin make the selected run strictly interior:
    // qx <= -1 there. When qy >= -0.5 the rounded rectangle SDF no longer
    // depends on qx; when qy is smaller, coverage is already saturated.
    // Sample retained pixels at their original coordinates, including when
    // the rectangle or corner radius is fractional.
    let margin = corner + 2.0;
    let x = ShadowAxis::new(x0, width, surface.x, surface.right(), margin, blur);
    let y = ShadowAxis::new(y0, height, surface.y, surface.bottom(), margin, blur);
    let cw = width - x.omitted;
    let ch = height - y.omitted;
    // Keep the original SIMD path when compacting would save little work.
    if u64::from(cw) * u64::from(ch) > area / 2 {
        return None;
    }

    let mut compact = Vec::with_capacity((cw * ch * 4) as usize);
    for row in 0..ch {
        let py = (y0 + y.source(row)) as f32 + 0.5;
        for col in 0..cw {
            let px = (x0 + x.source(col)) as f32 + 0.5;
            compact.extend_from_slice(&shadow_texel(px, py, surface, corner, color));
        }
    }
    if area >= 500_000 {
        eprintln!("BENCH_SHADOW_COMPACT w={width} h={height} cw={cw} ch={ch} blur={blur} geometry={surface:?} r={corner}");
    }
    // Same exact two-pass kernel and rounding as the full raster. Removing
    // only redundant samples from the interior preserves every tap sequence.
    blur::blur_buffer(&mut compact, cw, ch, blur);

    let stride = cw as usize * 4;
    let row_len = width as usize * 4;
    let mut expanded = Vec::with_capacity((area * 4) as usize);
    let mut previous = None;
    for row in 0..height {
        let source_row = y.compact(row);
        if previous == Some(source_row) {
            let tail = expanded.len();
            expanded.extend_from_within(tail - row_len..tail);
        } else {
            let off = source_row as usize * stride;
            let source = &compact[off..off + stride];
            if x.omitted == 0 {
                expanded.extend_from_slice(source);
            } else {
                let split = (x.representative as usize + 1) * 4;
                expanded.extend_from_slice(&source[..split]);
                let pixel = &source[split - 4..split];
                for _ in 0..x.omitted {
                    expanded.extend_from_slice(pixel);
                }
                expanded.extend_from_slice(&source[split..]);
            }
        }
        previous = Some(source_row);
    }
    Some(expanded)
}

fn full_shadow_pixels(
    raster: MaskRaster,
    expanded_surface: &Rect,
    r: f32,
    blur_radius: u32,
    shadow_color: Color,
) -> Vec<u8> {
    let MaskRaster {
        x0,
        y0,
        width: w,
        height: h,
    } = raster;
    let mut mask = vec![0u8; (w * h * 4) as usize];

    for my in 0..h {
        let fy = (y0 + my) as f32 + 0.5;
        for mx in 0..w {
            let fx = (x0 + mx) as f32 + 0.5;
            let coverage = sdf_rounded_rect_coverage(fx, fy, expanded_surface, r);
            if coverage > 0.0 {
                let alpha = (shadow_color.a as f32 * coverage).round().clamp(0.0, 255.0) as u8;
                let off = ((my * w + mx) * 4) as usize;
                mask[off] = ((shadow_color.b as u16 * alpha as u16 + 127) / 255) as u8;
                mask[off + 1] = ((shadow_color.g as u16 * alpha as u16 + 127) / 255) as u8;
                mask[off + 2] = ((shadow_color.r as u16 * alpha as u16 + 127) / 255) as u8;
                mask[off + 3] = alpha;
            }
        }
    }

    if blur_radius > 0 {
        blur::blur_buffer(&mut mask, w, h, blur_radius);
    }

    mask
}

impl BoxShadow {
    /// Generate a shadow mask without compositing into the framebuffer.
    ///
    /// Returns `None` if the shadow has zero area (degenerate bounds).
    /// The returned mask contains pre-blurred BGRA pixels ready for
    /// [`Self::composite_shadow_mask`].
    pub fn generate_shadow_mask(
        fb_width: u32,
        fb_height: u32,
        params: &ShadowParams,
    ) -> Option<ShadowMask> {
        let ShadowParams {
            surface_rect,
            corner_radius,
            spread,
            blur_radius,
            offset_x,
            offset_y,
            shadow_color,
        } = *params;

        if blur_radius == 0 && spread <= 0.0 {
            return None;
        }

        let expand = spread + blur_radius as f32;
        let shadow_rect = Rect::new(
            surface_rect.x - expand + offset_x,
            surface_rect.y - expand + offset_y,
            surface_rect.width + expand * 2.0,
            surface_rect.height + expand * 2.0,
        );

        let mut x0 = (shadow_rect.x.max(0.0) as u32).min(fb_width);
        let mut y0 = (shadow_rect.y.max(0.0) as u32).min(fb_height);
        let mut x1 = (shadow_rect.right().ceil() as u32).min(fb_width);
        let mut y1 = (shadow_rect.bottom().ceil() as u32).min(fb_height);

        // Damage-confine the shadow mask (t82). The mask is only EVER composited
        // through the per-thread write-scissor (`composite_shadow_mask` consults
        // `scissor_allows` per pixel), so on a partial-damage frame we need not
        // compute the SDF + blur over the FULL shadow rect — only over the part
        // that can actually be written. The composited result is BYTE-IDENTICAL:
        //   * the SDF coverage is a pure per-pixel function (no neighbour reads),
        //     so any pixel computed at all is exact;
        //   * the subsequent `blur_buffer` over the mask samples ±blur_radius, so
        //     we keep a margin of `blur_radius` around the scissor — every pixel
        //     inside the scissor then sees the same neighbourhood (clamp-to-edge)
        //     as the full mask would, since the SDF outside the surface is 0 and
        //     the margin reaches past any non-zero coverage feeding a scissor pixel.
        // When no scissor is set this is a no-op (full shadow rect, as before).
        if let Some(s) = crate::rasterizer::write_scissor() {
            let m = blur_radius;
            let sx0 = (s.x.max(0.0) as u32).saturating_sub(m);
            let sy0 = (s.y.max(0.0) as u32).saturating_sub(m);
            let sx1 = (s.right().ceil().max(0.0) as u32).saturating_add(m);
            let sy1 = (s.bottom().ceil().max(0.0) as u32).saturating_add(m);
            x0 = x0.max(sx0);
            y0 = y0.max(sy0);
            x1 = x1.min(sx1);
            y1 = y1.min(sy1);
        }

        let w = x1.saturating_sub(x0);
        let h = y1.saturating_sub(y0);
        if w == 0 || h == 0 {
            return None;
        }

        let expanded_surface = Rect::new(
            surface_rect.x - spread + offset_x,
            surface_rect.y - spread + offset_y,
            surface_rect.width + spread * 2.0,
            surface_rect.height + spread * 2.0,
        );
        let r = (corner_radius + spread)
            .min(expanded_surface.width / 2.0)
            .min(expanded_surface.height / 2.0)
            .max(0.0);

        let raster = MaskRaster {
            x0,
            y0,
            width: w,
            height: h,
        };
        let compact = if std::env::var_os("LIQUIDE_BENCH_CARDINAL_REFERENCE").is_none() {
            compact_shadow_pixels(raster, &expanded_surface, r, blur_radius, shadow_color)
        } else {
            None
        };
        let mask = if let Some(compact) = compact {
            compact
        } else {
            if u64::from(w) * u64::from(h) >= 500_000 {
                eprintln!("BENCH_SHADOW_FALLBACK w={w} h={h} geometry={expanded_surface:?} r={r} blur={blur_radius}");
            }
            full_shadow_pixels(raster, &expanded_surface, r, blur_radius, shadow_color)
        };

        Some(ShadowMask {
            pixels: mask,
            x0,
            y0,
            width: w,
            height: h,
        })
    }

    /// Composite a pre-rendered shadow mask into the framebuffer.
    ///
    /// The shadow mask holds premultiplied BGRA pixels; compositing is a
    /// per-pixel Porter-Duff SrcOver (`out = src + dst * (1 - src.a)`). The hot
    /// path vectorizes this row-by-row using the shared `liquide_simd` SrcOver
    /// scanline kernel (the SAME wide SSE2/AVX2/AVX-512 runtime-dispatched kernel
    /// the blend/blit paths use). The SIMD kernel is BIT-FOR-BIT identical to the
    /// scalar `blend::blend_src_over` here: both compute `(d * inv_a + 127) / 255`
    /// (the SIMD `(x + 128 + ((x + 128) >> 8)) >> 8` form equals `(x + 127) / 255`
    /// for every `x` in `0..=255*255`, the full range of `d * inv_a`), and a
    /// zero-alpha mask pixel is a SrcOver no-op exactly like the scalar `a == 0`
    /// skip. The kernel operates on raw bytes (alpha at byte 3, per-channel
    /// SrcOver), so it is only applied when the framebuffer is `Bgra8` — the same
    /// channel order as the BGRA mask. For any other format we fall back to the
    /// scalar `Color`-based path (which converts per pixel), preserving output.
    ///
    /// The per-thread write-scissor (t80) is honoured by clamping each row's
    /// destination span to the scissor window ONCE per row (rows outside the
    /// scissor's y-range are skipped entirely), instead of a per-pixel
    /// `scissor_allows` test — an exact equivalent because the scissor is a single
    /// rectangular `[x0,x1) × [y0,y1)` window.
    pub fn composite_shadow_mask(fb: &mut FrameBuffer, mask: &ShadowMask) {
        Self::composite_shadow_mask_at(fb, mask, mask.x0, mask.y0);
    }

    pub(crate) fn composite_shadow_mask_at(
        fb: &mut FrameBuffer,
        mask: &ShadowMask,
        x0: u32,
        y0: u32,
    ) {
        use liquide_compositor::pixel::PixelFormat;

        // Vectorized fast path: only valid when the framebuffer's byte order
        // matches the mask's (BGRA). The SrcOver scanline kernel blends raw bytes
        // with alpha at offset 3, so applying it to an Rgba8 buffer would blend
        // the mask's B onto the framebuffer's R, etc. — wrong. Other formats take
        // the scalar (Color-converting) path below, byte-identical to before.
        if fb.format == PixelFormat::Bgra8 {
            let fb_w = fb.width;
            let fb_h = fb.height;
            let stride = fb.stride as usize;
            let mw = mask.width;
            let mh = mask.height;

            let Some(pixels) = fb.pixels_mut() else {
                return; // GPU-backed framebuffer: nothing to composite into.
            };

            for my in 0..mh {
                let dy = y0 + my;
                if dy >= fb_h {
                    break;
                }
                // Clamp this row's destination span [x0, x0+mw) to the framebuffer
                // AND the write-scissor (in BOTH axes — a row outside the
                // scissor's y-range is dropped entirely). Equivalent to the
                // per-pixel scissor_allows test, but resolved once per row.
                let row_x0 = x0;
                let row_x1 = (x0 + mw).min(fb_w);
                let (cx0, cy0, cx1, cy1) =
                    crate::rasterizer::scissor_clamp_window(row_x0, dy, row_x1, dy + 1);
                if cx1 <= cx0 || cy1 <= cy0 {
                    continue;
                }
                let span = (cx1 - cx0) as usize;
                let src_col = (cx0 - x0) as usize;
                let src_off = ((my * mw) as usize + src_col) * 4;
                let dst_off = dy as usize * stride + cx0 as usize * 4;
                let bytes = span * 4;
                if src_off + bytes > mask.pixels.len() || dst_off + bytes > pixels.len() {
                    continue;
                }
                liquide_simd::blend::blend_scanline_src_over(
                    &mut pixels[dst_off..dst_off + bytes],
                    &mask.pixels[src_off..src_off + bytes],
                );
            }
            return;
        }

        // Scalar fallback (non-BGRA framebuffers): per-pixel SrcOver via `Color`,
        // byte-identical to the historic path.
        for my in 0..mask.height {
            for mx in 0..mask.width {
                let off = ((my * mask.width + mx) * 4) as usize;
                let src = Color::from_bgra_bytes([
                    mask.pixels[off],
                    mask.pixels[off + 1],
                    mask.pixels[off + 2],
                    mask.pixels[off + 3],
                ]);
                if src.a == 0 {
                    continue;
                }
                let dx = x0 + mx;
                let dy = y0 + my;
                // Confine to the per-thread write-scissor (t80) so a shadow does
                // not paint outside the damage rect on a partial frame.
                if !crate::rasterizer::scissor_allows(dx, dy) {
                    continue;
                }
                let dst = fb.get_pixel(dx, dy);
                let result = blend::blend_src_over(dst, src);
                fb.set_pixel(dx, dy, result);
            }
        }
    }

    /// Render a box shadow with specific parameters.
    ///
    /// Generates the shadow mask and composites it in one step.
    /// For cached rendering, use [`Self::generate_shadow_mask`] and
    /// [`Self::composite_shadow_mask`] separately.
    pub fn render_shadow(fb: &mut FrameBuffer, params: &ShadowParams) {
        if let Some(mask) = Self::generate_shadow_mask(fb.width, fb.height, params) {
            Self::composite_shadow_mask(fb, &mask);
        }
    }
}

impl Effect for BoxShadow {
    fn render(&self, fb: &mut FrameBuffer, region: Rect, params: &EffectParams) {
        let shadow_color = Color::new(0, 0, 0, 80);
        BoxShadow::render_shadow(
            fb,
            &ShadowParams {
                surface_rect: region,
                corner_radius: 8.0,
                spread: params.shadow_spread as f32,
                blur_radius: params.shadow_blur_radius,
                offset_x: 0.0,
                offset_y: 4.0,
                shadow_color,
            },
        );
    }

    fn estimated_cost_ms(&self, region: Rect) -> f64 {
        let area = (region.width * region.height) as f64;
        (area / (1920.0 * 1080.0)) * 1.0
    }
}

/// Inner glow effect.
///
/// Draws a soft inset border using a signed distance field from the rounded
/// rect edges. Uses Screen blend mode for a light highlight effect.
pub struct InnerGlow;

#[cfg(test)]
thread_local! {
    /// Area (px) of the LAST inner-glow iteration window. Lets a test prove the
    /// clip-confinement actually shrinks the per-pixel SDF work (t119 #2), which a
    /// pure output check cannot, since the compositor scissor already keeps the
    /// OUTPUT correct even when iterating the full bounds.
    pub(crate) static LAST_GLOW_ITER_PX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl InnerGlow {
    /// Render an inner glow with specific parameters (no damage clip).
    pub fn render_glow(
        fb: &mut FrameBuffer,
        region: Rect,
        corner_radius: f32,
        glow_width: f32,
        glow_color: Color,
    ) {
        Self::render_glow_clipped(fb, region, corner_radius, glow_width, glow_color, None);
    }

    /// Render an inner glow, confining its WRITES to `clip` (the active damage
    /// rect) AND the per-thread write-scissor (t80), while keeping the rounded-rect
    /// SDF shape anchored to the full `region` (t119 #2). On a partial-damage frame
    /// this stops the glow from re-running over the FULL glass bounds every frame
    /// when only a tiny on-glass region changed — the glow output is identical
    /// inside the clip and untouched outside it (the glow is positional, each pixel
    /// independent), so confining the iteration window is byte-identical to the
    /// full pass within the damage rect. `clip = None` keeps the historic
    /// full-bounds behaviour.
    pub fn render_glow_clipped(
        fb: &mut FrameBuffer,
        region: Rect,
        corner_radius: f32,
        glow_width: f32,
        glow_color: Color,
        clip: Option<Rect>,
    ) {
        if glow_width <= 0.0 || glow_color.is_transparent() {
            return;
        }

        let mut x0 = (region.x.max(0.0) as u32).min(fb.width);
        let mut y0 = (region.y.max(0.0) as u32).min(fb.height);
        let mut x1 = (region.right().ceil() as u32).min(fb.width);
        let mut y1 = (region.bottom().ceil() as u32).min(fb.height);

        // Confine the ITERATION window (not the SDF shape) to the damage clip and
        // the hard write-scissor, so a partial-damage frame touches O(clip) pixels
        // instead of the full glass bounds. Each glow pixel is computed solely from
        // its (fx,fy) vs `region`, so a clipped window is byte-identical to the
        // full pass for every pixel it does emit.
        if let Some(c) = clip {
            x0 = x0.max((c.x.max(0.0) as u32).min(fb.width));
            y0 = y0.max((c.y.max(0.0) as u32).min(fb.height));
            x1 = x1.min((c.right().ceil().max(0.0) as u32).min(fb.width));
            y1 = y1.min((c.bottom().ceil().max(0.0) as u32).min(fb.height));
        }
        let (x0, y0, x1, y1) = crate::rasterizer::scissor_clamp_window(x0, y0, x1, y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        // Test-only: record the iteration-window area so a regression that reverts
        // the clip-confinement (iterating the FULL glass bounds) is caught by a
        // cost assertion, not only by the compositor scissor (which would still
        // make the OUTPUT correct while paying full per-pixel SDF cost — the t119
        // #2 cost regression).
        #[cfg(test)]
        LAST_GLOW_ITER_PX.with(|c| c.set(((x1 - x0) * (y1 - y0)) as usize));

        let r = corner_radius
            .min(region.width / 2.0)
            .min(region.height / 2.0)
            .max(0.0);

        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            for x in x0..x1 {
                let fx = x as f32 + 0.5;

                // Compute signed distance to the rounded rect boundary
                // Negative = inside, positive = outside
                let outer_coverage = sdf_rounded_rect_coverage(fx, fy, &region, r);
                if outer_coverage <= 0.0 {
                    continue; // Outside the shape
                }

                // Compute distance from the edge inward
                // The SDF gives us approximate distance via the coverage gradient
                let dist_from_edge = sdf_rounded_rect_distance(fx, fy, &region, r);

                // Only glow near the edge (within glow_width pixels inside)
                if dist_from_edge > glow_width || dist_from_edge < 0.0 {
                    continue;
                }

                // Fade from full glow at edge to zero at glow_width
                let t = 1.0 - dist_from_edge / glow_width;
                let alpha = (glow_color.a as f32 * t * outer_coverage)
                    .round()
                    .clamp(0.0, 255.0) as u8;

                if alpha == 0 {
                    continue;
                }

                let src = Color::new(
                    ((glow_color.r as u16 * alpha as u16 + 127) / 255) as u8,
                    ((glow_color.g as u16 * alpha as u16 + 127) / 255) as u8,
                    ((glow_color.b as u16 * alpha as u16 + 127) / 255) as u8,
                    alpha,
                );

                let dst = fb.get_pixel(x, y);
                let result = blend::blend_screen(dst, src);
                fb.set_pixel(x, y, result);
            }
        }
    }
}

impl Effect for InnerGlow {
    fn render(&self, fb: &mut FrameBuffer, region: Rect, params: &EffectParams) {
        let glow_color = Color::new(255, 255, 255, 60);
        InnerGlow::render_glow(fb, region, 8.0, params.inner_glow_width, glow_color);
    }

    fn estimated_cost_ms(&self, region: Rect) -> f64 {
        let perimeter = 2.0 * (region.width + region.height) as f64;
        perimeter * 0.001
    }
}

/// Compute pixel coverage for a rounded rectangle using SDF. Returns 0.0–1.0.
fn sdf_rounded_rect_coverage(fx: f32, fy: f32, rect: &Rect, radius: f32) -> f32 {
    let d = sdf_rounded_rect(fx, fy, rect, radius);
    // d < 0 means inside, d > 0 means outside
    // Anti-alias over 1 pixel
    (-d + 0.5).clamp(0.0, 1.0)
}

/// Compute the minimum distance from a point inside the rounded rect to its edge.
/// Returns 0.0 at the edge, positive towards the interior.
fn sdf_rounded_rect_distance(fx: f32, fy: f32, rect: &Rect, radius: f32) -> f32 {
    let d = sdf_rounded_rect(fx, fy, rect, radius);
    (-d).max(0.0) // d is negative inside, so -d is positive distance inward from edge
}

/// Signed distance from a point to the boundary of a rounded rectangle.
/// Negative = inside, positive = outside.
fn sdf_rounded_rect(fx: f32, fy: f32, rect: &Rect, radius: f32) -> f32 {
    // Transform to rect-local coordinates centered at the rect center
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let hx = rect.width * 0.5;
    let hy = rect.height * 0.5;

    // Absolute position relative to rect center (exploit symmetry)
    let px = (fx - cx).abs();
    let py = (fy - cy).abs();

    // Distance to inner rounded rect
    let qx = px - (hx - radius);
    let qy = py - (hy - radius);

    let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let inside = qx.max(qy).min(0.0);

    outside + inside - radius
}

#[cfg(test)]
mod shadow_composite_tests {
    use super::*;
    use liquide_compositor::pixel::PixelFormat;

    #[test]
    fn compact_large_shadows_match_full_pixels() {
        let colors = [Color::new(0, 0, 0, 120), Color::new(9, 47, 239, 177)];
        let cases = [
            (
                100,
                90,
                753,
                457,
                Rect::new(111.0, 105.0, 704.0, 410.0),
                12.0,
                1,
            ),
            (
                430,
                92,
                443,
                477,
                Rect::new(111.0, 105.0, 704.0, 410.0),
                12.0,
                12,
            ),
            (
                91,
                220,
                745,
                95,
                Rect::new(111.0, 105.0, 704.0, 410.0),
                3.0,
                4,
            ),
            (
                190,
                25,
                161,
                605,
                Rect::new(110.0, 125.0, 900.0, 416.0),
                32.0,
                8,
            ),
            (
                0,
                0,
                511,
                409,
                Rect::new(-95.0, -117.0, 640.0, 400.0),
                6.0,
                2,
            ),
            (350, 60, 1273, 1696, Rect::new(192.25, 115.125, 1460.75, 1410.25), 12.0, 1),
            (8, 24, 540, 461, Rect::new(-40.75, 95.625, 490.875, 395.25), 12.625, 7),
            (21840, 24023, 589, 493, Rect::new(21900.001, 24001.125, 503.375, 482.875), 11.5, 10),
        ];
        for (x, y, w, h, surface, corner, blur) in cases {
            for color in colors {
                let raster = MaskRaster {
                    x0: x,
                    y0: y,
                    width: w,
                    height: h,
                };
                let full = full_shadow_pixels(raster, &surface, corner, blur, color);
                let compact = compact_shadow_pixels(raster, &surface, corner, blur, color)
                    .expect("fixture should take the compact path");
                let mismatch = full.iter().zip(&compact).position(|(a, b)| a != b);
                assert_eq!(compact.len(), full.len());
                assert!(
                    mismatch.is_none(),
                    "shadow {w}x{h} at {x},{y}, r={corner} blur={blur} first mismatch {mismatch:?}"
                );
            }
        }
    }

    /// Reference scalar composite — a verbatim copy of the HISTORIC per-pixel
    /// `composite_shadow_mask` (Color + `blend_src_over` + per-pixel
    /// `scissor_allows`). The vectorized production path MUST equal this byte-for-
    /// byte. If `composite_shadow_mask` ever drifts from the scalar SrcOver math
    /// (different rounding, channel order, or scissor handling), the equality
    /// assertions below go RED.
    fn composite_scalar_reference(fb: &mut FrameBuffer, mask: &ShadowMask) {
        for my in 0..mask.height {
            for mx in 0..mask.width {
                let off = ((my * mask.width + mx) * 4) as usize;
                let src = Color::from_bgra_bytes([
                    mask.pixels[off],
                    mask.pixels[off + 1],
                    mask.pixels[off + 2],
                    mask.pixels[off + 3],
                ]);
                if src.a == 0 {
                    continue;
                }
                let dx = mask.x0 + mx;
                let dy = mask.y0 + my;
                if !crate::rasterizer::scissor_allows(dx, dy) {
                    continue;
                }
                let dst = fb.get_pixel(dx, dy);
                let result = blend::blend_src_over(dst, src);
                fb.set_pixel(dx, dy, result);
            }
        }
    }

    /// Deterministic non-flat backdrop so the SrcOver dst varies per pixel.
    fn paint_backdrop(fb: &mut FrameBuffer) {
        for y in 0..fb.height {
            for x in 0..fb.width {
                let c = Color::new(
                    (x.wrapping_mul(13).wrapping_add(7)) as u8,
                    (y.wrapping_mul(11).wrapping_add(29)) as u8,
                    ((x ^ y).wrapping_mul(5)) as u8,
                    255,
                );
                fb.set_pixel(x, y, c);
            }
        }
    }

    fn make_mask(fb_w: u32, fb_h: u32, color: Color, blur: u32, spread: f32) -> Option<ShadowMask> {
        let params = ShadowParams {
            surface_rect: Rect::new(20.0, 18.0, 90.0, 70.0),
            corner_radius: 12.0,
            spread,
            blur_radius: blur,
            offset_x: 0.0,
            offset_y: 0.0,
            shadow_color: color,
        };
        BoxShadow::generate_shadow_mask(fb_w, fb_h, &params)
    }

    /// SIMD composite output == scalar composite output, BIT-FOR-BIT, across a
    /// sweep of shadow alphas, colours, blur radii and spreads (which vary the
    /// mask size + per-pixel alpha). assert_eq, not ±1.
    #[test]
    fn simd_composite_is_byte_identical_to_scalar() {
        let fb_w = 160u32;
        let fb_h = 140u32;
        let colors = [
            Color::new(0, 0, 0, 180),
            Color::new(255, 0, 0, 64),
            Color::new(40, 120, 200, 255),
            Color::new(17, 240, 33, 1),
            Color::new(200, 200, 200, 128),
        ];
        for color in colors {
            for &blur in &[0u32, 1, 3, 8, 16] {
                for &spread in &[0.0f32, 4.0, 9.0] {
                    let Some(mask) = make_mask(fb_w, fb_h, color, blur, spread) else {
                        continue;
                    };

                    let mut fb_simd = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
                    paint_backdrop(&mut fb_simd);
                    let mut fb_ref = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
                    paint_backdrop(&mut fb_ref);

                    BoxShadow::composite_shadow_mask(&mut fb_simd, &mask);
                    composite_scalar_reference(&mut fb_ref, &mask);

                    let a = fb_simd.pixels().to_vec();
                    let b = fb_ref.pixels().to_vec();
                    assert_eq!(
                        a, b,
                        "SIMD composite differs from scalar: color={color:?} blur={blur} spread={spread}"
                    );
                }
            }
        }
    }

    /// SIMD composite honours the write-scissor IDENTICALLY to the per-pixel
    /// scalar `scissor_allows` path: only the scissor window is touched, and the
    /// touched pixels match the scalar blend bit-for-bit. Catches a row-span
    /// scissor-clamp bug (writing outside the damage rect) or a different value.
    #[test]
    fn simd_composite_respects_scissor_byte_identical() {
        let fb_w = 160u32;
        let fb_h = 140u32;
        let mask = make_mask(fb_w, fb_h, Color::new(0, 0, 0, 200), 8, 6.0).expect("mask");

        for &(sx, sy, sw, sh) in &[
            (30.0f32, 25.0, 40.0, 35.0),
            (0.0, 0.0, 50.0, 50.0),
            (60.0, 50.0, 90.0, 80.0),
            (45.0, 40.0, 7.0, 9.0), // tiny, smaller than a SIMD chunk
        ] {
            let scissor = Rect::new(sx, sy, sw, sh);

            let mut fb_simd = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
            paint_backdrop(&mut fb_simd);
            let prev = crate::rasterizer::set_write_scissor(Some(scissor));
            BoxShadow::composite_shadow_mask(&mut fb_simd, &mask);
            crate::rasterizer::set_write_scissor(prev);

            let mut fb_ref = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
            paint_backdrop(&mut fb_ref);
            let prev = crate::rasterizer::set_write_scissor(Some(scissor));
            composite_scalar_reference(&mut fb_ref, &mask);
            crate::rasterizer::set_write_scissor(prev);

            assert_eq!(
                fb_simd.pixels().to_vec(),
                fb_ref.pixels().to_vec(),
                "SIMD scissored composite differs from scalar for scissor={scissor:?}"
            );

            // And nothing was written outside the scissor (vs a sharp baseline).
            let mut sharp = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
            paint_backdrop(&mut sharp);
            let (wx0, wy0, wx1, wy1) = (
                sx as u32,
                sy as u32,
                (sx + sw).ceil() as u32,
                (sy + sh).ceil() as u32,
            );
            for y in 0..fb_h {
                for x in 0..fb_w {
                    let inside = x >= wx0 && x < wx1 && y >= wy0 && y < wy1;
                    if !inside {
                        assert_eq!(
                            fb_simd.get_pixel(x, y),
                            sharp.get_pixel(x, y),
                            "SIMD composite wrote OUTSIDE scissor at ({x},{y})"
                        );
                    }
                }
            }
        }
    }

    /// Manual bench (run with `--ignored --nocapture`): scalar vs SIMD composite
    /// for a chrome-scale (1948×~40 statusbar) shadow mask over a 1080p frame,
    /// many iterations. Reports ms/iter for each path. Not an assertion.
    #[test]
    #[ignore]
    fn bench_shadow_composite_scalar_vs_simd() {
        use std::time::Instant;
        let fb_w = 1920u32;
        let fb_h = 1080u32;
        // A wide statusbar-like shadow + a tall window-like shadow.
        let params = ShadowParams {
            surface_rect: Rect::new(2.0, 0.0, 1948.0, 40.0),
            corner_radius: 0.0,
            spread: 2.0,
            blur_radius: 12,
            offset_x: 0.0,
            offset_y: 4.0,
            shadow_color: Color::new(0, 0, 0, 160),
        };
        let mask = BoxShadow::generate_shadow_mask(fb_w, fb_h, &params).expect("mask");
        let iters = 200u32;

        let mut fb = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
        paint_backdrop(&mut fb);
        let t = Instant::now();
        for _ in 0..iters {
            composite_scalar_reference(&mut fb, &mask);
        }
        let scalar_ms = t.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        let mut fb = FrameBuffer::new(fb_w, fb_h, PixelFormat::Bgra8);
        paint_backdrop(&mut fb);
        let t = Instant::now();
        for _ in 0..iters {
            BoxShadow::composite_shadow_mask(&mut fb, &mask);
        }
        let simd_ms = t.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        // Mask regenerate cost (the chrome BoxShadows per-frame cost the cache removes).
        let t = Instant::now();
        for _ in 0..iters {
            let _ = BoxShadow::generate_shadow_mask(fb_w, fb_h, &params);
        }
        let regen_ms = t.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        println!(
            "SHADOW COMPOSITE bench (statusbar 1948x{} mask):\n  \
             scalar composite : {scalar_ms:.3} ms\n  \
             SIMD   composite : {simd_ms:.3} ms  ({:.2}x)\n  \
             mask regenerate  : {regen_ms:.3} ms  (eliminated per-frame by cache; lookup ~0)",
            mask.height,
            scalar_ms / simd_ms.max(1e-9),
        );
    }
}
