//! Area element: a filled polygon with an outline, authored as a ring.

use crate::scene::plot::GeoPolygon;
use crate::scene::plot::element::{
    DashStyle, Element, ElementCommon, ElementId, ElementKind, FillStyle,
};
use crate::scene::plot::layers::LayerId;
use crate::scene::plot::line::bounds_of;

#[derive(Clone, Debug, PartialEq)]
pub struct AreaElement {
    pub common: ElementCommon,
    pub ring: Vec<[f64; 2]>,
    /// Outline pattern (`Solid`, dashed or dotted).
    pub dash: DashStyle,
    /// Interior pattern (`Solid`, hatch, cross hatch or dots).
    pub fill_style: FillStyle,
}

impl AreaElement {
    pub fn new(id: ElementId, layer: LayerId, ring: Vec<[f64; 2]>) -> Self {
        Self {
            common: ElementCommon::new(id, layer),
            ring,
            dash: DashStyle::Solid,
            fill_style: FillStyle::Solid,
        }
    }

    pub fn set_dash(&mut self, dash: DashStyle) {
        self.dash = dash;
    }

    pub fn set_fill_style(&mut self, fill_style: FillStyle) {
        self.fill_style = fill_style;
    }

    pub fn to_geo(&self) -> GeoPolygon {
        GeoPolygon {
            ring: self.ring.clone(),
            fill: self.resolved_fill(),
            stroke: self.resolved_stroke(),
            width_px: self.resolved_stroke_px(),
        }
    }

    pub fn translate(&mut self, dlon: f64, dlat: f64) {
        for point in &mut self.ring {
            point[0] += dlon;
            point[1] += dlat;
        }
    }

    pub fn bounds(&self) -> Option<[f64; 4]> {
        bounds_of(&self.ring)
    }

    /// Label anchor: the ring's vertex average, matching the ring centre the
    /// tessellator uses for fills.
    pub fn label_anchor(&self) -> Option<[f64; 2]> {
        if self.ring.is_empty() {
            return None;
        }
        let count = self.ring.len() as f64;
        let lon = self.ring.iter().map(|point| point[0]).sum::<f64>() / count;
        let lat = self.ring.iter().map(|point| point[1]).sum::<f64>() / count;
        Some([lon, lat])
    }
}

impl Element for AreaElement {
    fn common(&self) -> &ElementCommon {
        &self.common
    }

    fn common_mut(&mut self) -> &mut ElementCommon {
        &mut self.common
    }

    fn kind(&self) -> ElementKind {
        ElementKind::Area
    }
}
