//! Point element: a screen-sized marker at a geographic position.

use crate::scene::plot::GeoPoint;
use crate::scene::plot::element::{Element, ElementCommon, ElementId, ElementKind};
use crate::scene::plot::layers::LayerId;

/// Marker outline drawn by the point shader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointShape {
    /// Filled circle with a darker rim (the default).
    #[default]
    Disc,
    /// Axis-aligned square filling the same diameter.
    Square,
    /// Diamond (L1 ball) filling the same diameter.
    Diamond,
}

impl PointShape {
    /// Value carried in `PlotPointInstance::params.x`.
    pub fn code(self) -> f32 {
        match self {
            PointShape::Disc => 0.0,
            PointShape::Square => 1.0,
            PointShape::Diamond => 2.0,
        }
    }
}

/// A marker whose diameter is expressed in pixels, like the legacy
/// [`GeoPoint`] demo shape.
#[derive(Clone, Debug, PartialEq)]
pub struct PointElement {
    pub common: ElementCommon,
    pub lon: f64,
    pub lat: f64,
    pub size_px: f32,
    /// Marker outline; `Disc` unless the document asks otherwise.
    pub shape: PointShape,
}

impl PointElement {
    pub fn new(id: ElementId, layer: LayerId, lon: f64, lat: f64, size_px: f32) -> Self {
        Self {
            common: ElementCommon::new(id, layer),
            lon,
            lat,
            size_px,
            shape: PointShape::Disc,
        }
    }

    pub fn set_shape(&mut self, shape: PointShape) {
        self.shape = shape;
    }

    /// Legacy shape used by the tessellator.
    pub fn to_geo(&self) -> GeoPoint {
        GeoPoint {
            lon: self.lon,
            lat: self.lat,
            size_px: self.size_px,
            color: self.resolved_stroke(),
        }
    }

    pub fn translate(&mut self, dlon: f64, dlat: f64) {
        self.lon += dlon;
        self.lat += dlat;
    }

    pub fn position(&self) -> [f64; 2] {
        [self.lon, self.lat]
    }
}

impl Element for PointElement {
    fn common(&self) -> &ElementCommon {
        &self.common
    }

    fn common_mut(&mut self) -> &mut ElementCommon {
        &mut self.common
    }

    fn kind(&self) -> ElementKind {
        ElementKind::Point
    }
}
