//! Icon element: a textured quad at a geographic position.
//!
//! The geometry stays a screen-facing quad here; the icon atlas and the
//! instance buffer live in the label pass, so this type only carries the
//! placement, the optional PNG/SVG resource and the glyph fallback.

use crate::scene::plot::element::{Element, ElementCommon, ElementId, ElementKind};
use crate::scene::plot::layers::LayerId;

#[derive(Clone, Debug, PartialEq)]
pub struct IconElement {
    pub common: ElementCommon,
    pub lon: f64,
    pub lat: f64,
    /// Quad edge in pixels.
    pub size_px: f32,
    /// Clockwise rotation in degrees.
    pub rotation_deg: f32,
    /// Glyph fallback drawn when `asset` is `None`.
    pub icon: u32,
    /// Loaded PNG/SVG resource, as an index into the viewer's icon library.
    ///
    /// The glyph in `icon` stays as a fallback so a document stays renderable
    /// when its resource files are missing.
    pub asset: Option<u16>,
    /// Optional colour multiply for the resource; `None` draws it as authored.
    pub tint: Option<[f32; 4]>,
}

impl IconElement {
    pub fn new(id: ElementId, layer: LayerId, lon: f64, lat: f64, size_px: f32, icon: u32) -> Self {
        Self {
            common: ElementCommon::new(id, layer),
            lon,
            lat,
            size_px,
            rotation_deg: 0.0,
            icon,
            asset: None,
            tint: None,
        }
    }

    /// Draw a loaded icon resource instead of the glyph fallback.
    pub fn set_asset(&mut self, asset: u16) {
        self.asset = Some(asset);
    }

    /// Multiply the resource colour by `tint` (for state changes such as
    /// "selected" or a layer-wide dimming).
    pub fn set_tint(&mut self, tint: Option<[f32; 4]>) {
        self.tint = tint;
    }

    pub fn translate(&mut self, dlon: f64, dlat: f64) {
        self.lon += dlon;
        self.lat += dlat;
    }

    pub fn position(&self) -> [f64; 2] {
        [self.lon, self.lat]
    }
}

impl Element for IconElement {
    fn common(&self) -> &ElementCommon {
        &self.common
    }

    fn common_mut(&mut self) -> &mut ElementCommon {
        &mut self.common
    }

    fn kind(&self) -> ElementKind {
        ElementKind::Icon
    }
}
