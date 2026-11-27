//! Screen-space label layout: text, plates, declutter and leader lines.
//!
//! Labels cannot live in the world-space plot batches: their size is in pixels
//! and where they fit depends on the camera. Every frame this module projects
//! each label anchor, lays the text out with [`TextEngine`], places the plate
//! with a small declutter pass, and emits the screen-space quads that the single
//! text draw call consumes. The label rectangles it returns are the same boxes
//! the viewer hit-tests for dragging, so rendering and interaction cannot drift
//! apart.

use crate::gpu::pipelines::TextInstance;
use crate::math::geo::{Ellipsoid, lonlat_to_plane};
use crate::scene::SceneMode;
use crate::scene::plot::element::Element;
use crate::scene::plot::icon_image::IconLibrary;
use crate::scene::plot::{ElementId, LabelMode, PlotCamera, PlotDocument, PlotElement};
use crate::text::TextEngine;

/// Screen-space rectangle `[x0, y0, x1, y1]` of one placed label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelBox {
    pub id: ElementId,
    pub rect: [f32; 4],
}

/// Everything the label pass needs for one frame.
#[derive(Clone, Debug, Default)]
pub struct LabelFrame {
    pub instances: Vec<TextInstance>,
    pub boxes: Vec<LabelBox>,
}

const TEXT_PX: f32 = 13.0;
const TITLE_PX: f32 = 14.0;
const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 4.0;
const GAP: f32 = 3.0;
const LIFT_M: f64 = 320.0;
const PLATE_COLOR: [f32; 4] = [0.04, 0.07, 0.12, 0.86];
const BORDER_COLOR: [f32; 4] = [0.45, 0.62, 0.82, 0.95];
const TEXT_COLOR: [f32; 4] = [0.93, 0.96, 1.0, 1.0];
const TITLE_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const LEADER_COLOR: [f32; 4] = [0.55, 0.85, 1.0, 0.85];

/// Build the label quads and boxes for this frame.
///
/// `copies` are the plane world-copy offsets in metres (empty in 3D), so a label
/// whose element sits in the neighbouring world copy is placed in that copy.
pub fn layout(
    document: &PlotDocument,
    camera: &PlotCamera,
    copies: &[f64],
    anchor_plane: [f64; 2],
    mode: SceneMode,
    ellipsoid: Ellipsoid,
    screen: [f32; 2],
    engine: &mut TextEngine,
) -> LabelFrame {
    let mut frame = LabelFrame::default();
    let white = engine.white_uv();

    // Highest emphasis first, then insertion order, so important labels win the
    // declutter pass and the placement stays deterministic.
    let mut candidates: Vec<_> = document
        .draw_list()
        .into_iter()
        .filter_map(|id| {
            let element = document.element(id)?;
            let label = element.label()?;
            if !label.visible || label.text.is_empty() {
                return None;
            }
            let anchor = element.label_anchor()?;
            Some((id, label.clone(), anchor, element.emphasis().weight()))
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.3.partial_cmp(&a.3)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });

    let mut occupied: Vec<[f32; 4]> = Vec::new();
    for (id, spec, anchor_lonlat, _weight) in candidates {
        let world: [f32; 3] = match mode {
            SceneMode::Plane => {
                let point = lonlat_to_plane(anchor_lonlat[0], anchor_lonlat[1]);
                [
                    (point[0] - anchor_plane[0]) as f32,
                    (point[1] - anchor_plane[1]) as f32,
                    0.0,
                ]
            }
            SceneMode::Globe => {
                let point = ellipsoid.point(anchor_lonlat[0], anchor_lonlat[1], LIFT_M);
                [point[0] as f32, point[1] as f32, point[2] as f32]
            }
        };

        let Some(base) = project(camera, world, screen) else {
            continue;
        };
        let mut base = base;
        if mode == SceneMode::Plane {
            // Pick the world copy whose projection lands on screen.
            let mut chosen = None;
            for offset in copies {
                let Some(shifted) = project(
                    camera,
                    [world[0] + *offset as f32, world[1], world[2]],
                    screen,
                ) else {
                    continue;
                };
                if on_screen(shifted, screen) {
                    chosen = Some(shifted);
                    break;
                }
            }
            match chosen {
                Some(pixel) => base = pixel,
                None => {
                    if !on_screen(base, screen) {
                        continue;
                    }
                }
            }
        }

        let lines = label_lines(&spec);
        if lines.is_empty() {
            continue;
        }
        // Per-label style: text sizes, plate/border colours, padding and the
        // leader line all fall back to the pass defaults when unset, so a label
        // only pays for what it overrides.
        let pad = spec.padding.unwrap_or([PAD_X, PAD_Y]);
        let plate = spec.plate.unwrap_or(PLATE_COLOR);
        let border_color = spec.border.unwrap_or(BORDER_COLOR);
        let leader_color = spec.leader_color.unwrap_or(LEADER_COLOR);
        let leader_px = spec.leader_px.unwrap_or(1.5).clamp(0.5, 8.0);

        let mut quads = Vec::new();
        let mut width = 0.0_f32;
        let mut height = 0.0_f32;
        for (index, (text, px, color)) in lines.iter().enumerate() {
            let line = engine.layout_line(text, *px, *color, [pad[0], pad[1] + height]);
            width = width.max(line.width);
            quads.extend(line.quads.iter().copied());
            height += line.height;
            if index + 1 < lines.len() {
                height += GAP;
            }
        }
        let size = [width + pad[0] * 2.0, height + pad[1] * 2.0];
        log::debug!(
            "label {id:?}: {} lines, width {width:.1}, height {height:.1}, quad {} at {base:?}",
            lines.len(),
            quads.len()
        );
        let preferred = [spec.offset_px[0] as f32, spec.offset_px[1] as f32];

        let Some(origin) = place(preferred, base, size, screen, &occupied) else {
            continue;
        };
        let rect = [
            origin[0],
            origin[1],
            origin[0] + size[0],
            origin[1] + size[1],
        ];
        occupied.push(expand(rect, 2.0));

        frame.instances.push(quad(
            [origin[0] + size[0] * 0.5, origin[1] + size[1] * 0.5],
            size,
            0.0,
            white,
            plate,
        ));
        let border = 1.0;
        for (center, extent) in [
            (
                [origin[0] + size[0] * 0.5, origin[1] + border * 0.5],
                [size[0], border],
            ),
            (
                [
                    origin[0] + size[0] * 0.5,
                    origin[1] + size[1] - border * 0.5,
                ],
                [size[0], border],
            ),
            (
                [origin[0] + border * 0.5, origin[1] + size[1] * 0.5],
                [border, size[1]],
            ),
            (
                [
                    origin[0] + size[0] - border * 0.5,
                    origin[1] + size[1] * 0.5,
                ],
                [border, size[1]],
            ),
        ] {
            frame
                .instances
                .push(quad(center, extent, 0.0, white, border_color));
        }
        for glyph in quads {
            frame.instances.push(quad(
                [origin[0] + glyph.offset[0], origin[1] + glyph.offset[1]],
                glyph.size,
                0.0,
                glyph.uv,
                glyph.color,
            ));
        }

        if spec.leader && !rect_contains(rect, base) {
            let edge = nearest_edge_point(rect, base);
            let delta = [base[0] - edge[0], base[1] - edge[1]];
            let length = (delta[0] * delta[0] + delta[1] * delta[1]).sqrt();
            if length > 3.0 {
                frame.instances.push(quad(
                    [edge[0] + delta[0] * 0.5, edge[1] + delta[1] * 0.5],
                    [length, leader_px],
                    delta[1].atan2(delta[0]),
                    white,
                    leader_color,
                ));
            }
        }

        frame.boxes.push(LabelBox { id, rect });
    }

    frame
}

fn project(camera: &PlotCamera, world: [f32; 3], screen: [f32; 2]) -> Option<[f32; 2]> {
    let clip = camera.view_proj * glam::Vec4::new(world[0], world[1], world[2], 1.0);
    if clip.w <= 1.0e-6 {
        return None;
    }
    let pixel = [
        (clip.x / clip.w * 0.5 + 0.5) * screen[0],
        (0.5 - clip.y / clip.w * 0.5) * screen[1],
    ];
    (pixel[0].is_finite() && pixel[1].is_finite()).then_some(pixel)
}

fn on_screen(pixel: [f32; 2], screen: [f32; 2]) -> bool {
    pixel[0] >= 0.0 && pixel[0] <= screen[0] && pixel[1] >= 0.0 && pixel[1] <= screen[1]
}

fn label_lines(spec: &crate::scene::plot::LabelSpec) -> Vec<(String, f32, [f32; 4])> {
    let body_px = spec.font_px.unwrap_or(TEXT_PX).clamp(6.0, 64.0);
    // A body size override should also lift the title, but with the default body
    // size the title keeps its own constant.
    let title_px = spec
        .title_px
        .unwrap_or(if (body_px - TEXT_PX).abs() < f32::EPSILON {
            TITLE_PX
        } else {
            body_px + 1.0
        })
        .clamp(6.0, 72.0);
    let body_color = spec.text_color.unwrap_or(TEXT_COLOR);
    let title_color = spec.title_color.unwrap_or(TITLE_COLOR);
    let mut lines = Vec::new();
    match spec.mode {
        LabelMode::Simple => lines.push((spec.text.clone(), body_px, body_color)),
        LabelMode::Detail => {
            let title = if spec.title.is_empty() {
                spec.text.clone()
            } else {
                spec.title.clone()
            };
            if !title.is_empty() {
                lines.push((title, title_px, title_color));
            }
            let columns = spec.columns.max(1) as usize;
            let per_column = spec.rows_per_column().max(1);
            for row in 0..per_column {
                let mut line = String::new();
                for column in 0..columns {
                    let index = column * per_column + row;
                    let Some(entry) = spec.rows.get(index) else {
                        continue;
                    };
                    if !line.is_empty() {
                        line.push_str("   ");
                    }
                    line.push_str(&entry.key);
                    if !entry.value.is_empty() {
                        line.push_str(": ");
                        line.push_str(&entry.value);
                    }
                }
                if !line.is_empty() {
                    lines.push((line, body_px, body_color));
                }
            }
        }
    }
    lines
}

fn quad(
    center: [f32; 2],
    size: [f32; 2],
    rotation: f32,
    uv_rect: [f32; 4],
    color: [f32; 4],
) -> TextInstance {
    TextInstance {
        center_size: [center[0], center[1], size[0].max(1.0), size[1].max(1.0)],
        rot_pad: [rotation, 0.0, 0.0, 0.0],
        uv_rect,
        color,
    }
}

fn expand(rect: [f32; 4], pad: f32) -> [f32; 4] {
    [rect[0] - pad, rect[1] - pad, rect[2] + pad, rect[3] + pad]
}

fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

fn rect_contains(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0] && point[0] <= rect[2] && point[1] >= rect[1] && point[1] <= rect[3]
}

fn nearest_edge_point(rect: [f32; 4], point: [f32; 2]) -> [f32; 2] {
    [
        point[0].clamp(rect[0], rect[2]),
        point[1].clamp(rect[1], rect[3]),
    ]
}

/// Try the preferred offset, then a few fallbacks, keeping the first placement
/// that fits on screen and does not collide with an accepted label.
fn place(
    preferred: [f32; 2],
    anchor: [f32; 2],
    size: [f32; 2],
    screen: [f32; 2],
    occupied: &[[f32; 4]],
) -> Option<[f32; 2]> {
    let margin = 4.0;
    let step = size[1] + 4.0;
    let candidates = [
        preferred,
        [preferred[0], preferred[1] + step],
        [preferred[0], preferred[1] - step],
        [preferred[0] + size[0] + 10.0, preferred[1]],
        [preferred[0] - size[0] - 10.0, preferred[1]],
        [preferred[0], preferred[1] + step * 2.0],
        [preferred[0], preferred[1] - step * 2.0],
    ];
    for offset in candidates {
        let origin = [anchor[0] + offset[0], anchor[1] + offset[1]];
        let rect = [
            origin[0],
            origin[1],
            origin[0] + size[0],
            origin[1] + size[1],
        ];
        if rect[0] < margin
            || rect[1] < margin
            || rect[2] > screen[0] - margin
            || rect[3] > screen[1] - margin
        {
            continue;
        }
        if occupied.iter().any(|other| overlaps(rect, *other)) {
            continue;
        }
        return Some(origin);
    }
    None
}

/// Glyph drawn for each icon index, cycling through a small built-in set.
///
/// The icon atlas is the label atlas: a symbol glyph is a coverage cell like any
/// other, which keeps one pipeline and one draw call for both.
const ICON_GLYPHS: [&str; 8] = ["●", "◆", "▲", "■", "★", "✚", "✈", "⚑"];

/// Build the screen quads for every visible icon element this frame.
pub fn layout_icons(
    document: &PlotDocument,
    library: &IconLibrary,
    camera: &PlotCamera,
    copies: &[f64],
    anchor_plane: [f64; 2],
    mode: SceneMode,
    ellipsoid: Ellipsoid,
    screen: [f32; 2],
    engine: &mut TextEngine,
) -> Vec<TextInstance> {
    let mut instances = Vec::new();
    for id in document.draw_list() {
        let Some(PlotElement::Icon(icon)) = document.element(id) else {
            continue;
        };
        let world: [f32; 3] = match mode {
            SceneMode::Plane => {
                let point = lonlat_to_plane(icon.lon, icon.lat);
                [
                    (point[0] - anchor_plane[0]) as f32,
                    (point[1] - anchor_plane[1]) as f32,
                    0.0,
                ]
            }
            SceneMode::Globe => {
                let point = ellipsoid.point(icon.lon, icon.lat, LIFT_M);
                [point[0] as f32, point[1] as f32, point[2] as f32]
            }
        };
        let mut centre = project(camera, world, screen);
        if mode == SceneMode::Plane {
            centre = copies.iter().find_map(|offset| {
                let shifted = project(
                    camera,
                    [world[0] + *offset as f32, world[1], world[2]],
                    screen,
                )?;
                on_screen(shifted, screen).then_some(shifted)
            });
        }
        let Some(centre) = centre else {
            continue;
        };
        if !on_screen(centre, screen) {
            continue;
        }
        let rotation = icon.rotation_deg.to_radians();
        if let Some(uv) = icon.asset.and_then(|asset| library.uv(asset)) {
            // A loaded PNG/SVG resource: one quad. `rot_pad.y` selects between
            // "keep the authored colours" and "multiply by the tint".
            let (color, keep) = match icon.tint {
                Some(tint) => (tint, 0.0),
                None => ([1.0, 1.0, 1.0, 1.0], 1.0),
            };
            instances.push(TextInstance {
                center_size: [centre[0], centre[1], icon.size_px, icon.size_px],
                rot_pad: [rotation, keep, 0.0, 0.0],
                uv_rect: uv,
                color,
            });
            continue;
        }
        let glyph = ICON_GLYPHS[(icon.icon as usize) % ICON_GLYPHS.len()];
        let layout = engine.layout_line(glyph, icon.size_px, icon.resolved_stroke(), [0.0, 0.0]);
        let origin = [
            centre[0] - layout.width * 0.5,
            centre[1] - layout.height * 0.5,
        ];
        for quad in layout.quads {
            instances.push(TextInstance {
                center_size: [
                    origin[0] + quad.offset[0] + quad.size[0] * 0.5,
                    origin[1] + quad.offset[1] + quad.size[1] * 0.5,
                    quad.size[0],
                    quad.size[1],
                ],
                rot_pad: [rotation, 0.0, 0.0, 0.0],
                uv_rect: quad.uv,
                color: quad.color,
            });
        }
    }
    instances
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declutter_pushes_a_colliding_label_down() {
        let screen = [800.0, 600.0];
        let first = [100.0, 100.0, 220.0, 140.0];
        let origin = place([0.0, 0.0], [100.0, 100.0], [120.0, 40.0], screen, &[first]);
        assert_eq!(origin, Some([100.0, 144.0]));
    }

    #[test]
    fn off_screen_placement_is_rejected() {
        let screen = [200.0, 200.0];
        assert_eq!(
            place([0.0, 0.0], [190.0, 190.0], [60.0, 30.0], screen, &[]),
            None
        );
    }

    #[test]
    fn leader_direction_matches_the_anchor() {
        let rect = [0.0, 0.0, 100.0, 50.0];
        let anchor = [200.0, 25.0];
        assert_eq!(nearest_edge_point(rect, anchor), [100.0, 25.0]);
        assert!(!rect_contains(rect, anchor));
    }

    #[test]
    fn detail_rows_are_split_across_columns() {
        let spec = crate::scene::plot::LabelSpec::table(
            "Unit A",
            [
                ("range", "120 km"),
                ("speed", "240 kt"),
                ("fuel", "80%"),
                ("crew", "12"),
            ],
            2,
        );
        let lines = label_lines(&spec);
        assert_eq!(lines.len(), 3); // title + two rows per column
        assert!(lines[0].0.contains("Unit A"));
        assert!(lines[1].0.contains("range") && lines[1].0.contains("fuel"));
    }

    #[test]
    fn label_style_sets_sizes_and_colours() {
        let mut spec = crate::scene::plot::LabelSpec::table("Unit A", [("range", "120 km")], 1);
        spec.font_px = Some(20.0);
        spec.title_px = Some(26.0);
        spec.text_color = Some([1.0, 0.0, 0.0, 1.0]);
        spec.title_color = Some([0.0, 1.0, 0.0, 1.0]);
        let lines = label_lines(&spec);
        assert_eq!(lines[0].1, 26.0);
        assert_eq!(lines[0].2, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(lines[1].1, 20.0);
        assert_eq!(lines[1].2, [1.0, 0.0, 0.0, 1.0]);
    }
}
