//! Text layout and glyph atlas for the label pass.
//!
//! Shaping and fallback come from `cosmic-text` (which brings its own
//! `swash` rasteriser), and the glyphs are packed into one R8 atlas that the
//! label pipeline samples. A single white texel sits at the atlas origin so
//! label backgrounds and leader lines reuse the same texture, pipeline and
//! draw call as the text.
//!
//! The font is loaded at run time: the default is the system `msyh.ttc`
//! (Microsoft YaHei, so Chinese labels shape correctly), and `--font <path>`
//! replaces it. If neither can be read the system sans-serif fallback is used.

use std::path::{Path, PathBuf};

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};

/// Atlas edge in texels. 1024² at ~16 px covers a few thousand glyphs.
pub const ATLAS_SIZE: u32 = 1024;
/// Where the built-in system font lives on this machine.
pub const DEFAULT_FONT: &str = r"C:\Windows\Fonts\msyh.ttc";

/// One rasterised glyph placed in the atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphQuad {
    /// Top-left corner relative to the label origin, in pixels.
    pub offset: [f32; 2],
    pub size: [f32; 2],
    /// Atlas UV rect `(u0, v0, u1, v1)`.
    pub uv: [f32; 4],
    pub color: [f32; 4],
}

/// One laid-out line of text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextLineLayout {
    pub quads: Vec<GlyphQuad>,
    /// Advance width in pixels.
    pub width: f32,
    /// Line height in pixels.
    pub height: f32,
}

/// A shelf packer over one RGBA atlas.
///
/// Glyph coverage is stored as `(1, 1, 1, coverage)`, so the shader can simply
/// multiply the sampled texel by the instance colour. Colour icons (PNG or
/// rasterised SVG) are packed as-is and tinted white, which is why text, icon
/// images, label plates and leader lines share a single atlas and one draw call.
struct Atlas {
    data: Vec<u8>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_height: u32,
    /// Set when glyphs were added since the last upload.
    dirty: bool,
    /// Set when the atlas ran out of room and was reset; the caller re-lays out.
    overflowed: bool,
}

impl Atlas {
    fn new() -> Self {
        let mut data = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
        // White texel at the top-left: backgrounds and leader lines.
        data[0..4].copy_from_slice(&[255, 255, 255, 255]);
        Self {
            data,
            // Start below the white texel.
            shelf_x: 2,
            shelf_y: 0,
            shelf_height: 1,
            dirty: true,
            overflowed: false,
        }
    }

    fn clear(&mut self) {
        self.data.fill(0);
        self.data[0..4].copy_from_slice(&[255, 255, 255, 255]);
        self.shelf_x = 2;
        self.shelf_y = 0;
        self.shelf_height = 1;
        self.dirty = true;
    }

    /// UV rect of the white texel, inset by half a texel so filtering cannot
    /// pull in a neighbouring transparent texel.
    fn white_uv(&self) -> [f32; 4] {
        let size = ATLAS_SIZE as f32;
        let half = 0.5 / size;
        [half, half, 3.0 * half, 3.0 * half]
    }

    /// Reserve a `width x height` slot; `None` when the atlas is full.
    fn allocate(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width == 0 || height == 0 {
            return None;
        }
        if self.shelf_x + width + 1 > ATLAS_SIZE {
            self.shelf_y += self.shelf_height + 1;
            self.shelf_x = 0;
            self.shelf_height = 0;
        }
        if self.shelf_y + height + 1 > ATLAS_SIZE {
            self.overflowed = true;
            return None;
        }
        let slot = (self.shelf_x, self.shelf_y);
        self.shelf_x += width + 1;
        self.shelf_height = self.shelf_height.max(height);
        self.dirty = true;
        Some(slot)
    }

    /// UV rect of a slot, in atlas texture coordinates.
    fn uv_rect(x: u32, y: u32, width: u32, height: u32) -> [f32; 4] {
        let size = ATLAS_SIZE as f32;
        [
            x as f32 / size,
            y as f32 / size,
            (x + width) as f32 / size,
            (y + height) as f32 / size,
        ]
    }

    /// Pack one coverage bitmap as a white texel with `coverage` alpha.
    fn pack(&mut self, width: u32, height: u32, coverage: &[u8]) -> Option<[f32; 4]> {
        let (x, y) = self.allocate(width, height)?;
        for row in 0..height {
            let dst = (((y + row) * ATLAS_SIZE + x) * 4) as usize;
            let src = (row * width) as usize;
            for column in 0..width as usize {
                let alpha = coverage[src + column];
                self.data[dst + column * 4] = 255;
                self.data[dst + column * 4 + 1] = 255;
                self.data[dst + column * 4 + 2] = 255;
                self.data[dst + column * 4 + 3] = alpha;
            }
        }
        Some(Self::uv_rect(x, y, width, height))
    }

    /// Pack one RGBA bitmap unchanged (icon resources).
    fn pack_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) -> Option<[f32; 4]> {
        let (x, y) = self.allocate(width, height)?;
        for row in 0..height {
            let dst = (((y + row) * ATLAS_SIZE + x) * 4) as usize;
            let src = (row * width * 4) as usize;
            let count = width as usize * 4;
            self.data[dst..dst + count].copy_from_slice(&rgba[src..src + count]);
        }
        Some(Self::uv_rect(x, y, width, height))
    }
}

/// Shaping, rasterisation and atlas packing for label text.
pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    atlas: Atlas,
    family: Family<'static>,
    font_label: String,
    font_px: f32,
    line_px: f32,
}

impl TextEngine {
    /// `font_path` overrides the system font; `font_px` is the label text size.
    pub fn new(font_path: Option<&Path>, font_px: f32) -> Self {
        let mut font_system = FontSystem::new();
        let mut family = Family::SansSerif;
        let mut font_label = String::from("system sans-serif");

        let path: PathBuf = match font_path {
            Some(path) => path.to_path_buf(),
            None => PathBuf::from(DEFAULT_FONT),
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
                    .unwrap_or_else(|| "custom".to_string());
                font_system.db_mut().load_font_data(bytes);
                // `msyh.ttc` exposes "Microsoft YaHei"; a custom file keeps the
                // generic family so shaping still finds it through fallback.
                if name.to_lowercase().starts_with("msyh") {
                    family = Family::Name("Microsoft YaHei");
                } else {
                    family = Family::Name(Box::leak(name.clone().into_boxed_str()));
                }
                font_label = path.display().to_string();
            }
            Err(error) => {
                log::warn!(
                    "label font {} unavailable ({error}); falling back to the system sans-serif",
                    path.display()
                );
            }
        }

        let line_px = (font_px * 1.35).ceil();
        Self {
            font_system,
            swash_cache: SwashCache::new(),
            atlas: Atlas::new(),
            family,
            font_label,
            font_px,
            line_px,
        }
    }

    pub fn font_label(&self) -> &str {
        &self.font_label
    }

    pub fn font_px(&self) -> f32 {
        self.font_px
    }

    pub fn line_px(&self) -> f32 {
        self.line_px
    }

    /// Whether the atlas changed since the last [`Self::atlas_data`] call.
    pub fn atlas_dirty(&self) -> bool {
        self.atlas.dirty
    }

    pub fn atlas_data(&self) -> &[u8] {
        &self.atlas.data
    }

    /// Mark the atlas as uploaded (the renderer owns the GPU copy).
    pub fn atlas_uploaded(&mut self) {
        self.atlas.dirty = false;
    }

    /// UV rect of the white texel, for backgrounds and leader lines.
    pub fn white_uv(&self) -> [f32; 4] {
        self.atlas.white_uv()
    }

    /// Pack a colour icon bitmap (RGBA8) into the atlas; `None` when it is full.
    pub fn insert_icon(&mut self, width: u32, height: u32, rgba: &[u8]) -> Option<[f32; 4]> {
        self.atlas.pack_rgba(width, height, rgba)
    }

    /// Lay out one line at the given pixel size, returning quads relative to
    /// `origin` plus the advance width and line height.
    pub fn layout_line(
        &mut self,
        text: &str,
        px: f32,
        color: [f32; 4],
        origin: [f32; 2],
    ) -> TextLineLayout {
        let mut layout = TextLineLayout {
            quads: Vec::new(),
            width: 0.0,
            height: (px * 1.35).ceil(),
        };
        if text.is_empty() {
            return layout;
        }

        let metrics = Metrics::new(px, layout.height);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_size(&mut self.font_system, None, None);
        buffer.set_text(
            &mut self.font_system,
            text,
            Attrs::new().family(self.family.clone()),
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        for run in buffer.layout_runs() {
            // Glyph positions are absolute in the buffer, so the right edge of
            // the last glyph is a safer width than `run.line_w`: a line made of
            // several font runs (Latin + CJK fallback) reports one width per run.
            layout.width = layout.width.max(run.line_w);
            for glyph in run.glyphs.iter() {
                let physical = glyph.physical((0.0, 0.0), 1.0);
                let Some(image) = self
                    .swash_cache
                    .get_image(&mut self.font_system, physical.cache_key)
                else {
                    continue;
                };
                let placement = image.placement;
                let uv = match image.content {
                    cosmic_text::SwashContent::Mask => {
                        self.atlas
                            .pack(placement.width, placement.height, &image.data)
                    }
                    cosmic_text::SwashContent::Color => {
                        // Colour glyphs (emoji) are flattened to coverage here:
                        // the label pass tints by `color`, not by the glyph.
                        let coverage: Vec<u8> =
                            image.data.chunks_exact(4).map(|pixel| pixel[3]).collect();
                        self.atlas
                            .pack(placement.width, placement.height, &coverage)
                    }
                    _ => None,
                };
                let Some(uv) = uv else {
                    continue;
                };
                let x = physical.x as f32 + placement.left as f32;
                let y = run.line_y - physical.y as f32 - placement.top as f32;
                layout.quads.push(GlyphQuad {
                    offset: [origin[0] + x, origin[1] + y],
                    size: [placement.width as f32, placement.height as f32],
                    uv,
                    color,
                });
                layout.width = layout.width.max(x + placement.width as f32);
            }
        }

        if self.atlas.overflowed {
            // Drop the accumulated batch: the caller re-lays out everything
            // against a cleared atlas, so a partial frame is never uploaded.
            log::warn!("label atlas overflowed; clearing and re-laying out");
            self.atlas.clear();
            self.atlas.overflowed = false;
            layout.quads.single_clear();
        }
        layout
    }
}

/// Tiny helper so the overflow path above can stay a one-liner.
trait ClearQuads {
    fn single_clear(&mut self);
}

impl ClearQuads for Vec<GlyphQuad> {
    fn single_clear(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_layout_reports_width_and_quads() {
        let mut engine = TextEngine::new(None, 14.0);
        let layout = engine.layout_line("Unit A", 14.0, [1.0, 1.0, 1.0, 1.0], [0.0, 0.0]);
        assert!(layout.width > 0.0);
        assert!(!layout.quads.is_empty());
        assert!(engine.atlas_dirty());
    }

    #[test]
    fn empty_text_has_no_quads() {
        let mut engine = TextEngine::new(None, 14.0);
        let layout = engine.layout_line("", 14.0, [1.0; 4], [0.0, 0.0]);
        assert!(layout.quads.is_empty());
        assert_eq!(layout.width, 0.0);
    }

    #[test]
    fn atlas_has_a_usable_white_texel() {
        let engine = TextEngine::new(None, 14.0);
        assert_eq!(engine.atlas_data()[0], 255);
        let uv = engine.white_uv();
        assert!(uv[0] < uv[2] && uv[1] < uv[3]);
    }
}
