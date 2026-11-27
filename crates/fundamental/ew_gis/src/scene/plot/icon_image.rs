//! Icon resources: PNG bitmaps and SVG documents turned into atlas tiles.
//!
//! Icons are loaded once at start-up, rasterised to RGBA8 and packed into the
//! same atlas as label glyphs, so every icon in a scene still costs one quad in
//! a single draw call. SVG is rendered through `resvg`, which keeps gradients,
//! strokes and embedded text working without a second renderer.

use std::path::Path;

/// Longest side of a rasterised icon, in texels.
///
/// 128 px is the sweet spot for a situation display: legible when an icon is
/// drawn at 48 px, still cheap to pack into a 1024² atlas (64 icons fit).
pub const ICON_PX: u32 = 128;

/// A rasterised icon ready for atlas packing.
#[derive(Clone, Debug)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    /// RGBA8, row-major, straight (non-premultiplied) alpha.
    pub rgba: Vec<u8>,
}

impl IconBitmap {
    fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            rgba: vec![0; (width * height * 4) as usize],
        }
    }
}

/// Load a `.png`/`.jpg` bitmap or a `.svg` document.
pub fn load_icon(path: &Path) -> Result<IconBitmap, String> {
    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "svg" => load_svg(path),
        "png" | "jpg" | "jpeg" | "webp" => load_raster(path),
        other => Err(format!(
            "unsupported icon resource `{other}` (expected png, jpg, webp or svg)"
        )),
    }
}

fn load_raster(path: &Path) -> Result<IconBitmap, String> {
    let image = image::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let image = image.to_rgba8();
    let (width, height) = image.dimensions();
    let (width, height, image) = fit(width, height, image);
    Ok(IconBitmap {
        width,
        height,
        rgba: image.into_raw(),
    })
}

fn load_svg(path: &Path) -> Result<IconBitmap, String> {
    let data = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    if longest <= 0.0 {
        return Err(format!("{}: empty SVG viewport", path.display()));
    }
    let scale = ICON_PX as f32 / longest;
    let width = (size.width() * scale).round().max(1.0) as u32;
    let height = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).ok_or("icon bitmap allocation failed")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // `take` hands over the RGBA buffer; SVG pixels are already straight alpha.
    Ok(IconBitmap {
        width,
        height,
        rgba: pixmap.take(),
    })
}

/// Scale a loaded bitmap down so its longest side is `ICON_PX`.
fn fit(width: u32, height: u32, image: image::RgbaImage) -> (u32, u32, image::RgbaImage) {
    let longest = width.max(height);
    if longest <= ICON_PX {
        return (width, height, image);
    }
    let scale = ICON_PX as f32 / longest as f32;
    let target_width = (width as f32 * scale).round().max(1.0) as u32;
    let target_height = (height as f32 * scale).round().max(1.0) as u32;
    let resized = image::imageops::resize(
        &image,
        target_width,
        target_height,
        image::imageops::FilterType::Triangle,
    );
    (target_width, target_height, resized)
}

/// A solid colour fallback used when a resource fails to load, so a broken
/// file still produces a visible marker instead of an invisible element.
pub fn placeholder(color: [u8; 4]) -> IconBitmap {
    let mut bitmap = IconBitmap::empty(16, 16);
    for texel in bitmap.rgba.chunks_exact_mut(4) {
        texel.copy_from_slice(&color);
    }
    bitmap
}

/// Loaded icon resources, in load order.
///
/// [`crate::scene::plot::icon::IconElement::asset`] stores an index into this
/// list; the atlas rect is kept here because it is an engine-side detail the
/// document never needs to know.
#[derive(Default)]
pub struct IconLibrary {
    names: Vec<String>,
    sources: Vec<std::path::PathBuf>,
    uvs: Vec<Option<[f32; 4]>>,
}

impl IconLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Load one file and pack it into `engine`'s atlas.
    pub fn add_file(
        &mut self,
        name: String,
        path: &std::path::Path,
        engine: &mut crate::text::TextEngine,
    ) -> Result<u16, String> {
        let bitmap = load_icon(path)?;
        let uv = engine.insert_icon(bitmap.width, bitmap.height, &bitmap.rgba);
        if uv.is_none() {
            return Err(format!(
                "{}: icon atlas is full; the resource was not added",
                path.display()
            ));
        }
        self.names.push(name);
        self.sources.push(path.to_path_buf());
        self.uvs.push(uv);
        Ok((self.names.len() - 1) as u16)
    }

    /// Load every `.png`/`.jpg`/`.webp`/`.svg` file in `dir`, named by stem.
    pub fn add_dir(
        &mut self,
        dir: &std::path::Path,
        engine: &mut crate::text::TextEngine,
    ) -> usize {
        let Ok(entries) = std::fs::read_dir(dir) else {
            log::warn!("icon dir {} is unreadable", dir.display());
            return 0;
        };
        let mut loaded = 0;
        let mut paths: Vec<_> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .map(|ext| {
                        matches!(
                            ext.to_string_lossy().to_lowercase().as_str(),
                            "png" | "jpg" | "jpeg" | "webp" | "svg"
                        )
                    })
                    .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for path in paths {
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_else(|| "icon".to_string());
            match self.add_file(name.clone(), &path, engine) {
                Ok(index) => {
                    loaded += 1;
                    log::info!("icon {name} loaded from {}", path.display());
                    let _ = index;
                }
                Err(error) => log::warn!("icon {name} skipped: {error}"),
            }
        }
        loaded
    }

    /// Atlas rect for a resource index.
    pub fn uv(&self, index: u16) -> Option<[f32; 4]> {
        self.uvs.get(index as usize).copied().flatten()
    }

    pub fn name(&self, index: u16) -> Option<&str> {
        self.names.get(index as usize).map(|name| name.as_str())
    }

    /// Give every icon element an asset, cycling through the library.
    ///
    /// Documents carry no file paths, so the viewer binds resources to elements
    /// after both exist; glyphs stay as the fallback.
    pub fn assign(&self, document: &mut crate::scene::plot::PlotDocument) {
        if self.is_empty() {
            return;
        }
        let ids: Vec<_> = document
            .draw_list()
            .into_iter()
            .filter(|id| {
                matches!(
                    document.element(*id),
                    Some(crate::scene::plot::PlotElement::Icon(_))
                )
            })
            .collect();
        for (slot, id) in ids.into_iter().enumerate() {
            if let Some(crate::scene::plot::PlotElement::Icon(icon)) = document.element_mut(id) {
                icon.set_asset((slot % self.len()) as u16);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_is_solid_and_sized() {
        let bitmap = placeholder([255, 0, 0, 255]);
        assert_eq!((bitmap.width, bitmap.height), (16, 16));
        assert_eq!(bitmap.rgba.len(), 16 * 16 * 4);
        assert!(
            bitmap
                .rgba
                .chunks_exact(4)
                .all(|texel| texel == [255, 0, 0, 255])
        );
    }

    #[test]
    fn unknown_extension_is_reported() {
        let error = load_icon(Path::new("icon.gif")).unwrap_err();
        assert!(error.contains("unsupported icon resource"), "{error}");
    }

    #[test]
    fn svg_resources_rasterise_to_the_icon_budget() {
        let dir = std::env::temp_dir().join("ew_gis_icon_svg_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ring.svg");
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <circle cx="16" cy="16" r="12" fill="#ff8800"/>
        </svg>"##;
        std::fs::write(&path, svg).unwrap();
        let bitmap = load_icon(&path).unwrap();
        assert_eq!(bitmap.width.max(bitmap.height), ICON_PX);
        assert_eq!(
            bitmap.rgba.len(),
            (bitmap.width * bitmap.height * 4) as usize
        );
        let opaque = bitmap
            .rgba
            .chunks_exact(4)
            .filter(|texel| texel[3] > 0)
            .count();
        assert!(opaque > 100, "the filled circle should cover many texels");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn png_resources_load_with_alpha() {
        let dir = std::env::temp_dir().join("ew_gis_icon_png_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("square.png");
        let mut image = image::RgbaImage::new(8, 4);
        for texel in image.pixels_mut() {
            *texel = image::Rgba([10, 200, 40, 255]);
        }
        image.save(&path).unwrap();
        let bitmap = load_icon(&path).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (8, 4));
        assert_eq!(&bitmap.rgba[0..4], &[10, 200, 40, 255]);
        let _ = std::fs::remove_file(&path);
    }
}
