//! Visible 2D tile selection and instancing.
//!
//! Every visible target tile becomes one `TileInstance`. If the exact atlas
//! layer is missing, we sample the nearest resident ancestor (with the correct
//! child UV sub-rect); if no ancestor is resident yet, we sample layer 0 (the
//! equirectangular world base). The 3D globe resolves layers the same way in
//! `scene::globe`; this path is unchanged since stage 1.
//!
//! The column scan runs in *unwrapped* tile space: a view straddling the
//! antimeridian emits the columns of the neighbour world as well, each with
//! its own plane offset, while the atlas lookup uses the wrapped tile id. That
//! is what lets content cross from 180°E to 180°W without the map repeating
//! forever. The camera still keeps its centre inside ±180°, so at most one
//! extra world can appear next to the owned one.
//!
//! Web Mercator tiles stop at ±85.051128°, but the plane covers ±90°. The two
//! polar bands are filled with quads sampled from layer 0, whose equirectangular
//! V axis reaches the poles.

use bytemuck::{Pod, Zeroable};

use crate::gpu::texture::{TileArray, WORLD_LAYER};
use crate::math::camera::PlaneCamera;
use crate::math::geo::{
    EARTH_RADIUS, MAX_MERCATOR_LAT, TileId, lonlat_to_plane, lonlat_to_tile, tile_bounds,
    tile_uv_on_world,
};
use crate::tiles::TileSystem;

const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;
/// Two quads per tile, comfortably above the maximum visible count at the
/// clamped zoom range.
const MAX_VISIBLE_TILES: usize = 1024;
/// Upper bound on the number of world copies a single view may emit. The camera
/// clamp keeps the visible longitude span under two worlds, so three copies
/// would only appear if the clamp regressed.
const MAX_WORLD_COPIES: i64 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct TileInstance {
    pub center: [f32; 2],
    pub size: [f32; 2],
    pub uv_rect: [f32; 4],
    pub layer: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlaneStats {
    pub target_z: u32,
    pub visible_tiles: usize,
    pub exact_tiles: usize,
    pub fallback_tiles: usize,
    /// Number of world copies that emitted at least one instance, including the
    /// owned world (1 when the view does not straddle the seam).
    pub world_copies: usize,
}

pub struct PlaneScene {
    pub instances: Vec<TileInstance>,
    pub stats: PlaneStats,
    pub center_plane: [f64; 2],
    /// Ids of the tiles that produced an instance in the last [`Self::update`],
    /// in row-major order. The MVT layer consumes these as its visible set; the
    /// tile stats above stay count-only.
    pub visible_ids: Vec<TileId>,
}

impl Default for PlaneScene {
    fn default() -> Self {
        Self {
            instances: Vec::with_capacity(MAX_VISIBLE_TILES),
            stats: PlaneStats::default(),
            center_plane: [0.0; 2],
            visible_ids: Vec::with_capacity(MAX_VISIBLE_TILES),
        }
    }
}

impl PlaneScene {
    /// Rebuild instance data and queue missing exact tiles. Reuses the instance
    /// vector's capacity; no per-frame heap allocation after warmup.
    pub fn update(
        &mut self,
        camera: &PlaneCamera,
        tiles: &mut TileSystem,
        aspect: f64,
        viewport_height: f64,
    ) {
        self.instances.clear();
        self.visible_ids.clear();
        let center = lonlat_to_plane(camera.center_lon, camera.center_lat);
        self.center_plane = center;
        let (half_x, half_y) = camera.half_extent(aspect);
        let half_lon = half_x / EARTH_RADIUS / DEG_TO_RAD;
        let half_lat = half_y / EARTH_RADIUS / DEG_TO_RAD;
        let lon_min = camera.center_lon - half_lon;
        let lon_max = camera.center_lon + half_lon;
        let lat_min = (camera.center_lat - half_lat).max(-90.0);
        let lat_max = (camera.center_lat + half_lat).min(90.0);

        let mut z = camera.target_zoom(viewport_height);
        // Keep the visible set below the atlas capacity so queued exact tiles
        // are not evicted immediately at very large viewport/DPR combinations.
        let (mut x0, mut y0, mut x1, mut y1) = visible_range(z, lon_min, lon_max, lat_min, lat_max);
        while (x1 - x0 + 1) * (y1 as i64 - y0 as i64 + 1) > 56 && z > 1 {
            z -= 1;
            let range = visible_range(z, lon_min, lon_max, lat_min, lat_max);
            x0 = range.0;
            y0 = range.1;
            x1 = range.2;
            y1 = range.3;
        }

        let n = TileId::count(z).max(1) as i64;
        let mut exact = 0usize;
        let mut fallback = 0usize;
        let mut visible = 0usize;

        'tiles: for y in y0..=y1 {
            for unwrapped_x in x0..=x1 {
                if visible >= MAX_VISIBLE_TILES {
                    break 'tiles;
                }
                let wrapped_x = unwrapped_x.rem_euclid(n) as u32;
                let id = TileId::new(z, wrapped_x, y);
                let bounds = tile_bounds(id);

                let (layer, uv_rect, is_exact) = if let Some(layer) = tiles.array.lookup(id) {
                    (layer, [0.0, 0.0, 1.0, 1.0], true)
                } else if let Some((layer, uv)) = lookup_parent(&mut tiles.array, id) {
                    (layer, uv, false)
                } else {
                    (WORLD_LAYER as u8, tile_uv_on_world(id), false)
                };

                if is_exact {
                    exact += 1;
                } else {
                    fallback += 1;
                    // Queue the exact tile even when an ancestor already draws.
                    tiles.request(id);
                }

                let column_lon_min = -180.0 + 360.0 * unwrapped_x as f64 / n as f64;
                let column_lon_max = -180.0 + 360.0 * (unwrapped_x + 1) as f64 / n as f64;
                let center_lon = (column_lon_min + column_lon_max) * 0.5;
                let center_lat = bounds.center().1;
                let plane = lonlat_to_plane(center_lon, center_lat);
                let width = EARTH_RADIUS * (column_lon_max - column_lon_min) * DEG_TO_RAD;
                let height = EARTH_RADIUS * (bounds.lat_max - bounds.lat_min) * DEG_TO_RAD;

                self.instances.push(TileInstance {
                    center: [(plane[0] - center[0]) as f32, (plane[1] - center[1]) as f32],
                    size: [width as f32, height as f32],
                    uv_rect,
                    layer: layer as u32,
                });
                // The same wrapped tile can be visible twice (once per copy);
                // the MVT layer wants the set, not the duplicates.
                if !self.visible_ids.contains(&id) {
                    self.visible_ids.push(id);
                }
                visible += 1;
            }
        }

        // Polar caps: Mercator imagery stops at ±85.051128°, the plane does not.
        let first_copy = x0.div_euclid(n);
        let last_copy = x1.div_euclid(n);
        if lat_max > MAX_MERCATOR_LAT {
            visible += self.push_polar_cap(&center, first_copy, last_copy, true);
        }
        if lat_min < -MAX_MERCATOR_LAT {
            visible += self.push_polar_cap(&center, first_copy, last_copy, false);
        }

        self.stats = PlaneStats {
            target_z: z,
            visible_tiles: visible,
            exact_tiles: exact,
            fallback_tiles: fallback,
            world_copies: (last_copy - first_copy + 1).clamp(1, MAX_WORLD_COPIES + 1) as usize,
        };
    }

    /// One quad per visible world copy covering the band between the Mercator
    /// limit and a pole, sampled from the equirectangular world layer.
    fn push_polar_cap(
        &mut self,
        center: &[f64; 2],
        first_copy: i64,
        last_copy: i64,
        north: bool,
    ) -> usize {
        let cap_height = EARTH_RADIUS * (90.0 - MAX_MERCATOR_LAT) * DEG_TO_RAD;
        let center_lat = if north {
            (90.0 + MAX_MERCATOR_LAT) * 0.5
        } else {
            -((90.0 + MAX_MERCATOR_LAT) * 0.5)
        };
        let plane_y = lonlat_to_plane(0.0, center_lat)[1];
        // V runs from the pole (0 or 1) towards the Mercator limit.
        let v0 = if north {
            0.0
        } else {
            (90.0 + MAX_MERCATOR_LAT) / 180.0
        };
        let v1 = if north {
            (90.0 - MAX_MERCATOR_LAT) / 180.0
        } else {
            1.0
        };

        // The owned world is copy 0; copy k spans the same image shifted by
        // k full turns.
        let world_width = 2.0 * std::f64::consts::PI * EARTH_RADIUS;
        let mut pushed = 0;
        for copy in first_copy.max(-1)..=last_copy.min(1) {
            self.instances.push(TileInstance {
                center: [
                    (copy as f64 * world_width - center[0]) as f32,
                    (plane_y - center[1]) as f32,
                ],
                size: [world_width as f32, cap_height as f32],
                uv_rect: [0.0, v0 as f32, 1.0, v1 as f32],
                layer: WORLD_LAYER as u32,
            });
            pushed += 1;
        }
        pushed
    }

    pub fn instance_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.instances)
    }

    /// Visible tile ids from the last update (row-major, no duplicates).
    pub fn visible_ids(&self) -> &[TileId] {
        &self.visible_ids
    }
}

/// Unwrapped column range covering the visible longitudes. Columns outside
/// `[0, n)` belong to the neighbouring world copies.
fn visible_range(
    z: u32,
    lon_min: f64,
    lon_max: f64,
    lat_min: f64,
    lat_max: f64,
) -> (i64, u32, i64, u32) {
    let n = TileId::count(z).max(1) as i64;
    let x0 = tile_column(lon_min, n);
    let x1 = tile_column(lon_max - 1.0e-9, n).max(x0);
    let y0 = tile_row(lat_max, z);
    let y1 = tile_row(lat_min, z);
    (x0, y0.min(y1), x1, y1.max(y0))
}

/// Column index of `lon` in unwrapped tile space, where 0 starts at -180°.
fn tile_column(lon: f64, n: i64) -> i64 {
    ((lon + 180.0) / 360.0 * n as f64).floor() as i64
}

/// Tile row of `lat`, clamped into the pyramid. `lonlat_to_tile` already
/// clamps the latitude to the Mercator limit, which is what the atlas holds.
fn tile_row(lat: f64, z: u32) -> u32 {
    lonlat_to_tile(0.0, lat, z)
        .1
        .min(TileId::count(z).max(1) - 1)
}

/// Nearest resident ancestor, returning the child's UV sub-rect inside that
/// ancestor's Mercator tile.
fn lookup_parent(array: &mut TileArray, id: TileId) -> Option<(u8, [f32; 4])> {
    let mut child = id;
    let mut scale = 1.0f32;
    while let Some(parent) = child.parent() {
        scale *= 2.0;
        if let Some(layer) = array.lookup(parent) {
            let u0 = (id.x as f32 - parent.x as f32 * scale) / scale;
            let v0 = (id.y as f32 - parent.y as f32 * scale) / scale;
            let size = 1.0 / scale;
            return Some((layer, [u0, v0, u0 + size, v0 + size]));
        }
        child = parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_world_view_stays_on_one_copy() {
        let (x0, y0, x1, y1) = visible_range(3, -180.0, 180.0, -90.0, 90.0);
        assert_eq!(x0, 0);
        assert_eq!(x1, TileId::count(3) as i64 - 1);
        assert_eq!((y0, y1), (0, 7));
    }

    #[test]
    fn seam_view_extends_into_the_eastern_neighbour() {
        let (x0, _, x1, _) = visible_range(3, 170.0, 190.0, -10.0, 10.0);
        assert_eq!(x0, 7);
        // Column 8 is outside the pyramid: it is copy 1, column 0.
        assert_eq!(x1, TileId::count(3) as i64);
        assert_eq!((x1 as u32).rem_euclid(TileId::count(3)), 0);
    }

    #[test]
    fn seam_view_extends_into_the_western_neighbour() {
        let (x0, _, x1, _) = visible_range(3, -190.0, -170.0, -10.0, 10.0);
        assert_eq!(x0, -1);
        assert_eq!(x1, 0);
        assert_eq!((x0 as u32).rem_euclid(TileId::count(3)), 7);
    }

    #[test]
    fn centred_view_stays_inside_the_pyramid() {
        let (x0, _, x1, _) = visible_range(3, 110.0, 130.0, -10.0, 10.0);
        assert!(x0 >= 0 && x1 < TileId::count(3) as i64);
    }

    #[test]
    fn pole_view_still_covers_the_top_row() {
        // 90° has no Mercator row of its own and must clamp into row 0; the
        // polar cap above the tiles is requested separately.
        let (_, y0, _, y1) = visible_range(3, -10.0, 10.0, 60.0, 90.0);
        assert_eq!(y0, 0);
        assert!(y1 >= 1);
    }
}
