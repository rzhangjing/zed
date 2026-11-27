//! Line element: an open polyline authored as geographic vertices.

use crate::scene::plot::GeoPolyline;
use crate::scene::plot::element::{DashStyle, Element, ElementCommon, ElementId, ElementKind};
use crate::scene::plot::layers::LayerId;

#[derive(Clone, Debug, PartialEq)]
pub struct LineElement {
    pub common: ElementCommon,
    pub points: Vec<[f64; 2]>,
    /// Stroke pattern; `Solid` unless the document asks for a dashed or dotted
    /// line.
    pub dash: DashStyle,
}

impl LineElement {
    pub fn new(id: ElementId, layer: LayerId, points: Vec<[f64; 2]>) -> Self {
        Self {
            common: ElementCommon::new(id, layer),
            points,
            dash: DashStyle::Solid,
        }
    }

    pub fn set_dash(&mut self, dash: DashStyle) {
        self.dash = dash;
    }

    pub fn to_geo(&self) -> GeoPolyline {
        GeoPolyline {
            points: self.points.clone(),
            width_px: self.resolved_stroke_px(),
            color: self.resolved_stroke(),
        }
    }

    pub fn translate(&mut self, dlon: f64, dlat: f64) {
        for point in &mut self.points {
            point[0] += dlon;
            point[1] += dlat;
        }
    }

    /// Longitude/latitude bounds, used by box selection.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        bounds_of(&self.points)
    }

    /// Label anchor: the middle vertex of the path, so a long line carries its
    /// label along its body rather than at an end.
    pub fn label_anchor(&self) -> Option<[f64; 2]> {
        if self.points.is_empty() {
            return None;
        }
        Some(self.points[self.points.len() / 2])
    }
}

impl Element for LineElement {
    fn common(&self) -> &ElementCommon {
        &self.common
    }

    fn common_mut(&mut self) -> &mut ElementCommon {
        &mut self.common
    }

    fn kind(&self) -> ElementKind {
        ElementKind::Line
    }
}

/// `[lon_min, lat_min, lon_max, lat_max]`; `None` for an empty path.
pub fn bounds_of(points: &[[f64; 2]]) -> Option<[f64; 4]> {
    let first = points.first()?;
    let mut bounds = [first[0], first[1], first[0], first[1]];
    for point in points {
        bounds[0] = bounds[0].min(point[0]);
        bounds[1] = bounds[1].min(point[1]);
        bounds[2] = bounds[2].max(point[0]);
        bounds[3] = bounds[3].max(point[1]);
    }
    Some(bounds)
}
