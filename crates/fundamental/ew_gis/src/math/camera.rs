//! Cameras. All world positions are computed in `f64`; only the final
//! relative-to-render-origin positions become `f32` for the GPU.
//!
//! The plane camera is a narrow-FOV perspective camera at `(0, 0, height)` in a
//! render space whose origin is the ground point under the camera.
//!
//! The globe camera orbits the WGS84 ellipsoid. Its eye, target, and
//! view-projection matrix are `f64` ECEF values; the matrix is only converted to
//! `f32` once, after the `proj * view` product has been formed, so the GPU never
//! sees a `view` translation of ~6.4e6 metres combined with a small near-plane
//! distance.

use glam::{DMat4, DVec3, DVec4, Mat4, Vec3};

use crate::math::geo::{EARTH_RADIUS, Ellipsoid};

const DEG_TO_RAD: f64 = std::f64::consts::PI / 180.0;

/// Closest eye altitude above the ellipsoid (metres). At this altitude the
/// z=16 LOD level is reachable; `f32` vertex positions still quantise to ~0.5 m,
/// i.e. well under one pixel at 1080p.
pub const GLOBE_MIN_ALTITUDE: f64 = 2_000.0;
/// Farthest orbit distance from the Earth centre.
pub const GLOBE_MAX_DISTANCE: f64 = EARTH_RADIUS * 8.0;

/// Closest 2D eye altitude (metres), the same z=16 floor the globe uses.
pub const PLANE_MIN_HEIGHT: f64 = 20_000.0;
/// Absolute 2D eye-altitude ceiling (metres). The effective zoom-out limit is
/// viewport-dependent (`PlaneCamera::max_height` caps the visible longitude span
/// at 360°); this constant only guards a viewport narrower than tall, where one
/// world would need a taller eye than this.
pub const PLANE_MAX_HEIGHT: f64 = 80_000_000.0;

/// Vertical drag distance that scales the eye altitude by `e`. A 900 px drag
/// therefore spans ~15x in altitude, which matches the feel of the wheel zoom
/// without being as twitchy.
pub const HEIGHT_DRAG_E_FOLD_PX: f64 = 320.0;

/// Height change per wheel line in 2D, as an e-folding: one notch multiplies the
/// eye height by `exp(-0.08)`, i.e. ~8%. Deliberately small — a notched wheel
/// fires several lines per flick and the viewer glides toward the target height
/// over `ZOOM_GLIDE_SECONDS`, so a larger step would read as a jump.
pub const PLANE_WHEEL_E_FOLD: f64 = 0.08;
/// Altitude change per wheel line in 3D: one notch multiplies the eye altitude
/// (`distance − R`) by `exp(-0.09)`, i.e. ~8.6%. The step is a *ratio* of the
/// altitude rather than of the orbit distance, because the distance contains the
/// Earth radius: a distance ratio would always add ≈`R · fold` and one click near
/// the ground would jump to orbit.
pub const GLOBE_WHEEL_E_FOLD: f64 = 0.09;

/// Degrees the globe turns per pixel of drag at the default altitude.
///
/// Kept only as the value the scripted/orbit tests and the 1:1 fallback assume:
/// the live rate comes from [`GlobeCamera::orbit_degrees_per_pixel`], which
/// matches the cursor as the eye height changes.
pub const GLOBE_ORBIT_DEG_PER_PIXEL: f64 = 0.11;

/// Displayed latitude limit (degrees). The 2D plane shows exactly the
/// `[-90, 90]` range: the camera centre is clamped so that the visible span
/// never runs past a pole, and the world base map fills the polar caps the
/// Mercator tiles cannot cover.
pub const PLANE_LAT_LIMIT: f64 = 90.0;

#[derive(Clone, Debug)]
pub struct PlaneCamera {
    /// Geographic center of the view (degrees).
    pub center_lon: f64,
    pub center_lat: f64,
    /// Eye altitude above the z=0 plane, in metres.
    pub height: f64,
    pub fov_y_deg: f64,
    pub near: f32,
    pub far: f32,
}

impl Default for PlaneCamera {
    fn default() -> Self {
        Self {
            center_lon: 120.0,
            center_lat: 30.0,
            height: 9_000_000.0,
            fov_y_deg: 30.0,
            near: 500.0,
            far: 200_000_000.0,
        }
    }
}

impl PlaneCamera {
    /// Clamp the view to the world. The centre longitude wraps into
    /// `[-180, 180)` so the map can be panned east or west forever; the latitude
    /// is clamped so the *visible* span stays inside `[-90, 90]`, centreing on
    /// the equator when the whole world fits.
    pub fn clamp_center(&mut self) {
        self.center_lon = (self.center_lon + 180.0).rem_euclid(360.0) - 180.0;
        let half_lat = self.latitude_half_span_deg();
        let limit = (PLANE_LAT_LIMIT - half_lat).max(0.0);
        self.center_lat = self.center_lat.clamp(-limit, limit);
    }

    /// Half of the visible latitude span, in degrees.
    pub fn latitude_half_span_deg(&self) -> f64 {
        let half_y_m = self.height * (self.fov_y_deg * DEG_TO_RAD * 0.5).tan();
        half_y_m / EARTH_RADIUS * (1.0 / DEG_TO_RAD)
    }

    pub fn zoom_wheel(&mut self, line_delta: f32) {
        // Scroll up -> smaller altitude -> closer view. The per-line step is
        // small because the viewer eases to the target height over several
        // frames instead of applying the whole change on the event.
        let factor = (-line_delta as f64 * PLANE_WHEEL_E_FOLD).exp();
        self.height = (self.height * factor).clamp(PLANE_MIN_HEIGHT, PLANE_MAX_HEIGHT);
        // Zooming out widens the visible span, so the latitude clamp has to be
        // re-applied or the view could end up past a pole.
        self.clamp_center();
    }

    /// Middle-drag height control: `dy` is the pointer delta in pixels, positive
    /// downwards. Dragging down pulls the ground towards the viewer (zoom out);
    /// dragging up descends (zoom in). The altitude is scaled exponentially, so
    /// the gesture feels the same at 20 km and at 20 000 km.
    pub fn drag_height(&mut self, dy: f64) {
        if !dy.is_finite() || dy == 0.0 {
            return;
        }
        let factor = (dy / HEIGHT_DRAG_E_FOLD_PX).exp();
        self.height = (self.height * factor).clamp(PLANE_MIN_HEIGHT, PLANE_MAX_HEIGHT);
        self.clamp_center();
    }

    /// Pan in screen pixels: dragging the map right moves the camera west.
    pub fn pan_pixels(&mut self, dx: f64, dy: f64, viewport_height: f64) {
        let mpp = self.meters_per_pixel(viewport_height);
        let dlon = dx * mpp / (EARTH_RADIUS * DEG_TO_RAD);
        let dlat = dy * mpp / (EARTH_RADIUS * DEG_TO_RAD);
        self.center_lon -= dlon;
        self.center_lat += dlat;
        self.clamp_center();
    }

    pub fn meters_per_pixel(&self, viewport_height: f64) -> f64 {
        2.0 * self.height * (self.fov_y_deg * DEG_TO_RAD * 0.5).tan() / viewport_height.max(1.0)
    }

    pub fn half_extent(&self, aspect: f64) -> (f64, f64) {
        let half_y = self.height * (self.fov_y_deg * DEG_TO_RAD * 0.5).tan();
        (half_y * aspect.max(0.01), half_y)
    }

    /// The largest eye height whose visible width is still one whole world.
    ///
    /// The visible half width is `height · tan(fov/2) · aspect`, so fitting the
    /// full 360° of longitude (`π·EARTH_RADIUS` half width) fixes the ceiling for
    /// a given viewport aspect. Zooming out past it would show more than one
    /// world and leave empty margins at the sides. `PLANE_MAX_HEIGHT` stays as an
    /// absolute safety ceiling, so a viewport narrower than tall stops short of
    /// 360° rather than growing without bound.
    pub fn max_height(&self, aspect: f64) -> f64 {
        let half_width_per_height = (self.fov_y_deg * DEG_TO_RAD * 0.5).tan() * aspect.max(0.01);
        (std::f64::consts::PI * EARTH_RADIUS / half_width_per_height).min(PLANE_MAX_HEIGHT)
    }

    /// Clamp the height to the viewport-dependent zoom-out limit, then re-apply
    /// the centre clamps because the visible span depends on the height.
    pub fn clamp_height(&mut self, aspect: f64) {
        self.height = self.height.clamp(PLANE_MIN_HEIGHT, self.max_height(aspect));
        self.clamp_center();
    }

    /// World point under a screen pixel, in plane metres (`x` east, `y` north),
    /// as an absolute coordinate: it is equal across a zoom that keeps the point
    /// under the cursor, up to a whole circumference at the seam.
    pub fn world_point_at(&self, cursor: [f64; 2], screen: [f64; 2]) -> [f64; 2] {
        let mpp = self.meters_per_pixel(screen[1]);
        [
            self.center_lon * DEG_TO_RAD * EARTH_RADIUS + (cursor[0] - screen[0] * 0.5) * mpp,
            self.center_lat * DEG_TO_RAD * EARTH_RADIUS - (cursor[1] - screen[1] * 0.5) * mpp,
        ]
    }

    /// Put `anchor` (absolute plane metres) back under `cursor` at the current
    /// height. The viewer calls this every frame while a wheel zoom is easing, so
    /// the geography stays under the pointer for the whole glide.
    pub fn recenter_on(&mut self, anchor: [f64; 2], cursor: [f64; 2], screen: [f64; 2]) {
        let mpp = self.meters_per_pixel(screen[1]);
        self.center_lon =
            (anchor[0] - (cursor[0] - screen[0] * 0.5) * mpp) / (DEG_TO_RAD * EARTH_RADIUS);
        self.center_lat =
            (anchor[1] + (cursor[1] - screen[1] * 0.5) * mpp) / (DEG_TO_RAD * EARTH_RADIUS);
        self.clamp_center();
    }

    /// Wheel zoom anchored at `cursor`: the geographic point under the pointer
    /// stays under it while the scale changes, so zooming in pushes away from the
    /// cursor instead of from the middle of the window.
    pub fn zoom_wheel_at(&mut self, lines: f32, cursor: [f64; 2], screen: [f64; 2], aspect: f64) {
        let anchor = self.world_point_at(cursor, screen);
        self.zoom_wheel(lines);
        self.clamp_height(aspect);
        self.recenter_on(anchor, cursor, screen);
    }

    /// Camera position in the local render space (metres).
    pub fn eye(&self) -> [f32; 3] {
        [0.0, 0.0, self.height as f32]
    }

    pub fn view_proj(&self, aspect: f64) -> Mat4 {
        let eye = Vec3::new(0.0, 0.0, self.height as f32);
        let view = Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Y);
        let proj = Mat4::perspective_rh(
            (self.fov_y_deg as f32).to_radians(),
            aspect.max(0.01) as f32,
            self.near,
            self.far,
        );
        proj * view
    }

    pub fn target_zoom(&self, viewport_height: f64) -> u32 {
        crate::math::geo::zoom_for_height(self.height, viewport_height, self.fov_y_deg)
    }
}

/// One resolved globe camera: `f64` ECEF eye and view-projection plus the
/// `f32` clip-space matrix the uniform buffer needs.
#[derive(Clone, Debug)]
pub struct GlobeView {
    pub eye: [f64; 3],
    /// Eye position relative to the render origin, `f64` (and `f32` for the
    /// fragment shader's view vector).
    pub eye_relative: [f32; 3],
    pub view_proj: DMat4,
}

impl GlobeView {
    /// `f32` view-projection for the GPU uniform. The `f64` product is rounded
    /// once here; no per-vertex `f32` subtraction of huge ECEF values happens.
    pub fn view_proj_f32(&self) -> Mat4 {
        let cols = self.view_proj.to_cols_array().map(|value| value as f32);
        Mat4::from_cols_array(&cols)
    }

    pub fn eye_vec3(&self) -> DVec3 {
        DVec3::from_array(self.eye)
    }

    /// Frustum planes in the same ECEF space as the mesh vertices.
    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_proj(self.view_proj)
    }
}

#[derive(Clone, Debug)]
pub struct GlobeCamera {
    /// Longitude of the sub-camera point (what the view is centered on).
    pub yaw_deg: f64,
    /// Latitude of the sub-camera point.
    pub pitch_deg: f64,
    /// Eye distance from the Earth centre.
    pub distance: f64,
    pub fov_y_deg: f64,
}

impl Default for GlobeCamera {
    fn default() -> Self {
        Self {
            yaw_deg: 110.0,
            pitch_deg: 25.0,
            distance: EARTH_RADIUS * 3.2,
            fov_y_deg: 42.0,
        }
    }
}

impl GlobeCamera {
    /// Build the orbit camera for the same place and zoom as the plane camera.
    ///
    /// The eye height is carried over 1:1 (only clamped to the orbit limits) so
    /// a 2D ↔ 3D ↔ 2D round trip keeps the zoom instead of scaling it by the old
    /// 1.5x "sense of scale" factor on every switch.
    pub fn from_plane(plane: &PlaneCamera) -> Self {
        Self {
            yaw_deg: plane.center_lon,
            pitch_deg: plane.center_lat.clamp(-80.0, 80.0),
            distance: (EARTH_RADIUS + plane.height)
                .clamp(EARTH_RADIUS + GLOBE_MIN_ALTITUDE, GLOBE_MAX_DISTANCE),
            ..Default::default()
        }
    }

    /// Move the plane camera to this orbit's direction and altitude.
    ///
    /// The inverse of [`Self::from_plane`] within the orbit limits: the altitude
    /// becomes the eye height, clamped to the plane's own zoom range rather than
    /// a tighter one, so switching back and forth does not creep.
    pub fn apply_to_plane(&self, plane: &mut PlaneCamera) {
        plane.center_lon = self.yaw_deg;
        plane.center_lat = self.pitch_deg;
        plane.height = (self.distance - EARTH_RADIUS).clamp(PLANE_MIN_HEIGHT, PLANE_MAX_HEIGHT);
        plane.clamp_center();
    }

    /// Degrees the view has to turn so the grabbed surface point moves by one
    /// pixel.
    ///
    /// The point nearest the camera sits `distance - R` from the eye and is
    /// projected with `f = (h/2)/tan(fov/2)`, so one pixel of cursor travel is
    /// `(distance - R) / (R * f)` radians of rotation. A fixed rate cannot match
    /// the cursor: at the default 2.2 R altitude the correct rate is ~0.11°/px,
    /// while at 0.2 R it is ~0.01°/px, so a constant rate feels either glued or
    /// twice too fast depending on the zoom. The result is clamped because the
    /// 1:1 rate goes to zero as the eye reaches the surface.
    pub fn orbit_degrees_per_pixel(&self, viewport_height: f64) -> f64 {
        let half_height = (viewport_height.max(1.0)) * 0.5;
        let focal_px = half_height / (self.fov_y_deg.to_radians() * 0.5).tan();
        let depth = (self.distance - EARTH_RADIUS).max(EARTH_RADIUS * 0.02);
        (depth / (EARTH_RADIUS * focal_px))
            .to_degrees()
            .clamp(0.01, 0.30)
    }

    pub fn orbit_pixels(&mut self, dx: f64, dy: f64, viewport_height: f64) {
        let rate = self.orbit_degrees_per_pixel(viewport_height);
        self.yaw_deg = (self.yaw_deg - dx * rate).rem_euclid(360.0);
        if self.yaw_deg > 180.0 {
            self.yaw_deg -= 360.0;
        }
        self.pitch_deg = (self.pitch_deg + dy * rate).clamp(-85.0, 85.0);
    }

    /// One wheel notch changes the *altitude* by [`GLOBE_WHEEL_E_FOLD`].
    ///
    /// Scaling the altitude rather than the orbit distance is what makes every
    /// notch feel proportional: the distance also contains the Earth radius, so a
    /// fixed ratio on the distance would always add about `R · fold` ≈ 380 km,
    /// turning one click near the ground into a jump to orbit.
    pub fn zoom_wheel(&mut self, line_delta: f32) {
        let factor = (-line_delta as f64 * GLOBE_WHEEL_E_FOLD).exp();
        let altitude = self.altitude() * factor;
        self.distance =
            (EARTH_RADIUS + altitude).clamp(EARTH_RADIUS + GLOBE_MIN_ALTITUDE, GLOBE_MAX_DISTANCE);
    }

    /// Wheel zoom anchored at a pixel: the surface point under the pointer stays
    /// under the pointer, the way Cesium handles `zoomEventTypes` in 3D. Zooming
    /// about the view axis alone makes the target slide toward the middle of the
    /// window, which is what users report as "the zoom ignores the mouse".
    ///
    /// The orbit aim is solved iteratively because the pixel-to-angle rate changes
    /// with latitude and with the distance being changed.
    pub fn zoom_wheel_at(
        &mut self,
        line_delta: f32,
        cursor: [f64; 2],
        screen: [f64; 2],
        aspect: f64,
        ellipsoid: Ellipsoid,
    ) {
        let anchor = self.surface_point_at(cursor, screen, aspect, ellipsoid);
        self.zoom_wheel(line_delta);
        let Some(anchor) = anchor else {
            // The pointer is off the globe (space above the limb): there is no
            // surface point to hold, so the plain axial zoom is the right answer.
            return;
        };
        self.recenter_on(anchor, cursor, screen, aspect, ellipsoid);
    }

    /// Put `anchor` (ECEF metres) back under `cursor` by rotating the orbit. The
    /// viewer calls this every frame while a wheel zoom is easing, so the anchor
    /// stays under the pointer for the whole glide.
    pub fn recenter_on(
        &mut self,
        anchor: [f64; 3],
        cursor: [f64; 2],
        screen: [f64; 2],
        aspect: f64,
        ellipsoid: Ellipsoid,
    ) {
        let _ = self.try_recenter_on(anchor, cursor, screen, aspect, ellipsoid);
    }

    /// [`Self::recenter_on`], reporting whether the anchor actually landed under
    /// the cursor. A drag uses the `false` case to fall back to incremental
    /// rotation instead of freezing when the grabbed point leaves the visible
    /// disc.
    pub fn try_recenter_on(
        &mut self,
        anchor: [f64; 3],
        cursor: [f64; 2],
        screen: [f64; 2],
        aspect: f64,
        ellipsoid: Ellipsoid,
    ) -> bool {
        let saved = (self.yaw_deg, self.pitch_deg);
        if self.align_anchor(anchor, cursor, screen, aspect, ellipsoid) {
            return true;
        }
        // A large wheel step can throw the anchor hundreds of pixels away, which
        // is outside the basin the damped Newton converges from. Aim straight at
        // the anchor first, so the correction is only the cursor offset.
        let (anchor_lon, anchor_lat, _anchor_height) = ellipsoid.to_geodetic(anchor);
        self.yaw_deg = anchor_lon;
        self.pitch_deg = anchor_lat.clamp(-85.0, 85.0);
        if self.align_anchor(anchor, cursor, screen, aspect, ellipsoid) {
            return true;
        }
        // Neither basin converged (the anchor sits past the pitch limit, say).
        // Keep the new distance but put the aim back: a half-solved pose would
        // read as the globe jumping sideways, which is exactly what an anchored
        // zoom is supposed to prevent.
        self.yaw_deg = saved.0;
        self.pitch_deg = saved.1;
        false
    }

    /// Rotate the orbit until `anchor` projects onto `cursor`, within a quarter
    /// of a pixel. Returns `false` when the iteration did not converge.
    ///
    /// Newton on the two orbit angles, using the projection itself as the error
    /// function: the pixel-to-angle rate is not constant (it grows steeply near
    /// the limb), so an analytic FOV-per-pixel step oscillates there. Steps are
    /// damped because a full Newton step can overshoot when the anchor is close
    /// to the eye and the projection is strongly nonlinear.
    fn align_anchor(
        &mut self,
        anchor: [f64; 3],
        cursor: [f64; 2],
        screen: [f64; 2],
        aspect: f64,
        ellipsoid: Ellipsoid,
    ) -> bool {
        const DAMPING: f64 = 0.7;
        for _ in 0..24 {
            let Some(pixel) = self.project_point(anchor, aspect, screen, ellipsoid) else {
                return false;
            };
            let error_x = pixel[0] - cursor[0];
            let error_y = pixel[1] - cursor[1];
            if error_x.abs() < 0.25 && error_y.abs() < 0.25 {
                return true;
            }
            let step = 0.05;
            let (yaw, pitch) = (self.yaw_deg, self.pitch_deg);
            self.yaw_deg = yaw + step;
            let shifted_yaw = self.project_point(anchor, aspect, screen, ellipsoid);
            self.yaw_deg = yaw;
            self.pitch_deg = pitch + step;
            let shifted_pitch = self.project_point(anchor, aspect, screen, ellipsoid);
            self.yaw_deg = yaw;
            self.pitch_deg = pitch;
            let (Some(shifted_yaw), Some(shifted_pitch)) = (shifted_yaw, shifted_pitch) else {
                return false;
            };
            let j11 = (shifted_yaw[0] - pixel[0]) / step;
            let j21 = (shifted_yaw[1] - pixel[1]) / step;
            let j12 = (shifted_pitch[0] - pixel[0]) / step;
            let j22 = (shifted_pitch[1] - pixel[1]) / step;
            let det = j11 * j22 - j12 * j21;
            if det.abs() < 1.0e-9 {
                return false;
            }
            let yaw_step = DAMPING * (-j22 * error_x + j12 * error_y) / det;
            let pitch_step = DAMPING * (j21 * error_x - j11 * error_y) / det;
            self.yaw_deg = (yaw + yaw_step.clamp(-5.0, 5.0)).rem_euclid(360.0);
            if self.yaw_deg > 180.0 {
                self.yaw_deg -= 360.0;
            }
            self.pitch_deg = (pitch + pitch_step.clamp(-5.0, 5.0)).clamp(-85.0, 85.0);
        }
        false
    }

    /// Pixel position of an ECEF point under this camera, or `None` when it is
    /// behind the eye.
    pub fn project_point(
        &self,
        point: [f64; 3],
        aspect: f64,
        screen: [f64; 2],
        ellipsoid: Ellipsoid,
    ) -> Option<[f64; 2]> {
        let clip =
            self.view(aspect, ellipsoid).view_proj * DVec4::new(point[0], point[1], point[2], 1.0);
        if clip.w <= 1.0e-9 {
            return None;
        }
        Some([
            (clip.x / clip.w * 0.5 + 0.5) * screen[0],
            (0.5 - clip.y / clip.w * 0.5) * screen[1],
        ])
    }

    /// ECEF point of the ellipsoid under a pixel.
    pub fn surface_point_at(
        &self,
        cursor: [f64; 2],
        screen: [f64; 2],
        aspect: f64,
        ellipsoid: Ellipsoid,
    ) -> Option<[f64; 3]> {
        let inverse = self.view(aspect, ellipsoid).view_proj.inverse();
        let ndc = [
            cursor[0] / screen[0].max(1.0) * 2.0 - 1.0,
            1.0 - cursor[1] / screen[1].max(1.0) * 2.0,
        ];
        let near = inverse * DVec4::new(ndc[0], ndc[1], 0.0, 1.0);
        let far = inverse * DVec4::new(ndc[0], ndc[1], 1.0, 1.0);
        if near.w.abs() < 1.0e-12 || far.w.abs() < 1.0e-12 {
            return None;
        }
        let origin = near.truncate() / near.w;
        let target = far.truncate() / far.w;
        let direction = (target - origin).normalize_or_zero();
        if direction.length_squared() < 0.5 {
            return None;
        }
        ellipsoid.ray_intersection(origin.to_array(), direction.to_array())
    }

    /// Middle-drag height control: `dy` is the pointer delta in pixels, positive
    /// downwards. Dragging down climbs (zoom out), dragging up descends. The
    /// altitude scales exponentially so the gesture feels identical near the
    /// surface and at the outer orbit limit.
    pub fn drag_height(&mut self, dy: f64) {
        if !dy.is_finite() || dy == 0.0 {
            return;
        }
        let altitude = self.altitude().max(GLOBE_MIN_ALTITUDE);
        let factor = (dy / HEIGHT_DRAG_E_FOLD_PX).exp();
        let altitude = (altitude * factor).clamp(
            GLOBE_MIN_ALTITUDE,
            (GLOBE_MAX_DISTANCE - EARTH_RADIUS).max(GLOBE_MIN_ALTITUDE),
        );
        self.distance = EARTH_RADIUS + altitude;
    }

    /// Eye altitude above the ellipsoid, in metres.
    pub fn altitude(&self) -> f64 {
        (self.distance - EARTH_RADIUS).max(0.0)
    }

    /// Eye position in ECEF metres: the geodetic surface point under the camera
    /// plus `altitude` along its geodetic normal. The orbit radius is therefore
    /// the `distance` field at the equator and ~21 km smaller over the poles.
    pub fn eye_ecef(&self, ellipsoid: Ellipsoid) -> [f64; 3] {
        let surface = ellipsoid.surface(self.yaw_deg, self.pitch_deg);
        let normal = ellipsoid.normal(self.yaw_deg, self.pitch_deg);
        let altitude = self.altitude();
        [
            surface[0] + normal[0] * altitude,
            surface[1] + normal[1] * altitude,
            surface[2] + normal[2] * altitude,
        ]
    }

    /// Largest fraction of the globe's apparent radius at which a zoom anchor is
    /// still pinned under the pointer. Pinning a point that is nearly on the limb
    /// asks the aim to swing several degrees per zoom step, which reads as the
    /// globe jumping sideways; past this ratio the zoom falls back to the view
    /// axis, the way Cesium does when the pointer leaves the ellipsoid.
    pub const MAX_ANCHOR_RADIUS_RATIO: f64 = 0.7;

    /// Is `point` too close to the limb for a stable anchored zoom?
    ///
    /// Measured on screen rather than on the surface: the perspective compresses
    /// the last few degrees before the limb, so a point 15° off the view axis can
    /// already sit at 82% of the globe's visible radius.
    pub fn anchor_is_near_limb(&self, point: [f64; 3], ellipsoid: Ellipsoid) -> bool {
        let eye = self.eye_ecef(ellipsoid);
        let to_point = [point[0] - eye[0], point[1] - eye[1], point[2] - eye[2]];
        let point_length =
            (to_point[0] * to_point[0] + to_point[1] * to_point[1] + to_point[2] * to_point[2])
                .sqrt();
        let eye_length = (eye[0] * eye[0] + eye[1] * eye[1] + eye[2] * eye[2]).sqrt();
        if point_length <= 0.0 || eye_length <= 0.0 || eye_length <= ellipsoid.min_radius() {
            return true;
        }
        // cos(angle) between "eye → point" and "eye → Earth centre"; -1 means
        // the point is straight ahead, 0 means it is 90° off the axis.
        let cosine = -(to_point[0] * eye[0] + to_point[1] * eye[1] + to_point[2] * eye[2])
            / (point_length * eye_length);
        let off_axis = cosine.clamp(-1.0, 1.0).acos();
        let apparent_radius = (ellipsoid.min_radius() / eye_length).clamp(0.0, 1.0).asin();
        if apparent_radius <= 1.0e-6 {
            return false;
        }
        off_axis.sin() / apparent_radius.sin() > Self::MAX_ANCHOR_RADIUS_RATIO
    }

    /// Near/far planes for the globe projection.
    ///
    /// Depth choice (recorded per the stage-2 spec): a standard `[0,1]`
    /// projection with `Less` against a `Depth32Float` target. Reverse-Z was
    /// evaluated and is not needed here: the ellipsoid mesh is a single shell
    /// with no coplanar surfaces, and the only geometry that overlaps in depth
    /// is the skirt strip, which is deliberately behind the surface it hides.
    /// With `near = altitude * 0.08` the smallest depth step at the surface is
    /// still `near / altitude²` ≈ 4e-5 per metre at the 2 km floor, far above
    /// `f32` epsilon, so the near ground does not z-fight. Keeping the standard
    /// projection also leaves the 2D tile/icon passes untouched.
    pub fn near_far(&self, ellipsoid: Ellipsoid) -> (f32, f32) {
        let altitude = self.altitude();
        let near = (altitude * 0.08).clamp(20.0, 2_000_000.0) as f32;
        let far = (self.distance + ellipsoid.max_radius() * 2.0) as f32;
        (near, far)
    }

    /// Resolve the camera for one frame: `f64` ECEF eye, view-projection, and
    /// the `f32` values the uniform needs.
    pub fn view(&self, aspect: f64, ellipsoid: Ellipsoid) -> GlobeView {
        let eye = self.eye_ecef(ellipsoid);
        let eye_vec = DVec3::from_array(eye);
        // Screen-up is the local north tangent, not the radial direction: at
        // `pitch_deg == 0` the radial is parallel to the view direction and
        // `look_at` would become degenerate (NaN). North is tangent to the
        // ellipsoid and perpendicular to eye→center for every latitude in the
        // supported ±85° pitch range.
        let lat = self.pitch_deg.to_radians();
        let lon = self.yaw_deg.to_radians();
        let up_hint = DVec3::new(-lat.sin() * lon.cos(), -lat.sin() * lon.sin(), lat.cos());
        let dir = (DVec3::ZERO - eye_vec).normalize_or_zero();
        let up = (up_hint - dir * up_hint.dot(dir)).normalize_or_zero();
        let up = if up.length_squared() > 0.5 {
            up
        } else {
            // Polar fallback: use the local east tangent.
            let east = DVec3::new(-lon.sin(), lon.cos(), 0.0);
            (east - dir * east.dot(dir)).normalize_or_zero()
        };
        let (near, far) = self.near_far(ellipsoid);
        let view = DMat4::look_at_rh(eye_vec, DVec3::ZERO, up);
        let proj = DMat4::perspective_rh(
            (self.fov_y_deg * DEG_TO_RAD) as f64,
            aspect.max(0.01),
            near as f64,
            far as f64,
        );
        GlobeView {
            eye,
            eye_relative: [eye[0] as f32, eye[1] as f32, eye[2] as f32],
            view_proj: proj * view,
        }
    }
}

/// Six normalized clip-space planes (`n·p + d >= 0` is inside).
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    planes: [DVec4; 6],
}

impl Frustum {
    /// Gribb/Hartmann plane extraction for a wgpu-style projection
    /// (`z` in `0..1` after the perspective divide).
    pub fn from_view_proj(m: DMat4) -> Self {
        let row = |index: usize| {
            let r = DVec4::new(
                m.x_axis[index],
                m.y_axis[index],
                m.z_axis[index],
                m.w_axis[index],
            );
            r
        };
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);
        let raw = [
            r3 + r0, // left
            r3 - r0, // right
            r3 + r1, // bottom
            r3 - r1, // top
            r2,      // near (clip z >= 0)
            r3 - r2, // far (clip z <= w)
        ];
        let mut planes = [DVec4::ZERO; 6];
        for (index, plane) in raw.iter().enumerate() {
            let normal = DVec3::new(plane.x, plane.y, plane.z);
            let length = normal.length().max(1e-30);
            planes[index] = DVec4::new(
                plane.x / length,
                plane.y / length,
                plane.z / length,
                plane.w / length,
            );
        }
        Self { planes }
    }

    /// Conservative sphere test: false only when the sphere is fully outside a
    /// plane.
    pub fn intersects_sphere(&self, center: DVec3, radius: f64) -> bool {
        for plane in &self.planes {
            let normal = DVec3::new(plane.x, plane.y, plane.z);
            if normal.dot(center) + plane.w < -radius {
                return false;
            }
        }
        true
    }
}

/// Horizon (Earth-occlusion) test for the eye. A bounding sphere is rejected
/// only when it lies entirely beyond the tangent plane through the eye, using
/// the *polar* radius so the test never culls something that is visible.
#[derive(Clone, Copy, Debug)]
pub struct HorizonOccluder {
    eye: DVec3,
    eye_length: f64,
    radius_sq: f64,
}

impl HorizonOccluder {
    pub fn new(eye: DVec3, ellipsoid: Ellipsoid) -> Self {
        let radius = ellipsoid.min_radius();
        Self {
            eye,
            eye_length: eye.length().max(1.0),
            radius_sq: radius * radius,
        }
    }

    /// Signed distance from the sphere centre to the horizon plane is
    /// `(C·E - r²) / |E|`; the sphere is hidden when it is farther than its own
    /// radius on the far side.
    pub fn sphere_visible(&self, center: DVec3, radius: f64) -> bool {
        (center.dot(self.eye) - self.radius_sq) / self.eye_length >= -radius
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::geo::TileId;

    #[test]
    fn plane_half_extent_is_proportional_to_height() {
        let a = PlaneCamera::default();
        let mut b = a.clone();
        b.height *= 2.0;
        let (ax, ay) = a.half_extent(16.0 / 9.0);
        let (bx, by) = b.half_extent(16.0 / 9.0);
        assert!((bx / ax - 2.0).abs() < 1e-9);
        assert!((by / ay - 2.0).abs() < 1e-9);
    }

    #[test]
    fn plane_latitude_clamp_keeps_the_visible_span_inside_the_poles() {
        let mut camera = PlaneCamera::default();
        // Tall window at 9 000 km: the visible half span is ~21.7 degrees.
        let half = camera.latitude_half_span_deg();
        assert!((half - 21.7).abs() < 0.5, "half span {half}");
        camera.center_lat = 89.0;
        camera.clamp_center();
        assert!((camera.center_lat - (90.0 - half)).abs() < 1e-9);
        assert!(camera.center_lat + half <= 90.0 + 1e-9);
        camera.center_lat = -89.0;
        camera.clamp_center();
        assert!((camera.center_lat + (90.0 - half)).abs() < 1e-9);
    }

    #[test]
    fn plane_center_longitude_wraps_so_panning_never_stops() {
        let mut camera = PlaneCamera::default();
        camera.center_lon = 181.0;
        camera.clamp_center();
        assert!((camera.center_lon - -179.0).abs() < 1e-9);
        camera.center_lon = -181.0;
        camera.clamp_center();
        assert!((camera.center_lon - 179.0).abs() < 1e-9);

        // Dragging east keeps moving the map for ever: the centre wraps into
        // [-180, 180) but every drag step still advances the map by the same
        // distance, so the pan never hits a wall at the antimeridian.
        camera.center_lon = 170.0;
        let step_mpp = camera.meters_per_pixel(900.0);
        let step_deg = 2000.0 * step_mpp / (EARTH_RADIUS * DEG_TO_RAD);
        let mut unwrapped = 170.0;
        for _ in 0..24 {
            camera.pan_pixels(-2000.0, 0.0, 900.0);
            // Dragging left (negative dx) looks east, and the centre grows.
            unwrapped += step_deg;
            let expected = (unwrapped + 180.0).rem_euclid(360.0) - 180.0;
            assert!((camera.center_lon - expected).abs() < 1e-9);
            assert!(camera.center_lon >= -180.0 && camera.center_lon < 180.0);
        }
        assert!(unwrapped > 180.0, "the drag travelled past the seam");
    }

    #[test]
    fn plane_zoom_at_the_cursor_keeps_the_point_under_it() {
        let mut camera = PlaneCamera::default();
        let screen = [1600.0, 900.0];
        let cursor = [1180.0, 260.0];
        let before = camera.world_point_at(cursor, screen);
        let aspect = screen[0] / screen[1];
        camera.zoom_wheel_at(2.5, cursor, screen, aspect);
        let after = camera.world_point_at(cursor, screen);
        assert!(camera.height < PlaneCamera::default().height);
        assert!(
            (after[0] - before[0]).abs() < 1.0 && (after[1] - before[1]).abs() < 1.0,
            "anchored point moved: {before:?} -> {after:?}"
        );

        // Zooming out about the same pixel keeps it anchored too.
        camera.zoom_wheel_at(-6.0, cursor, screen, aspect);
        let after_out = camera.world_point_at(cursor, screen);
        assert!(
            (after_out[0] - before[0]).abs() < 1.0 && (after_out[1] - before[1]).abs() < 1.0,
            "anchored point moved while zooming out: {before:?} -> {after_out:?}"
        );
    }

    #[test]
    fn plane_zoom_out_centres_the_equator() {
        let aspect = 16.0 / 9.0;
        let mut camera = PlaneCamera::default();
        camera.center_lat = 60.0;
        camera.height = camera.max_height(aspect);
        camera.clamp_center();
        assert_eq!(camera.center_lat, 0.0);
        assert!(camera.latitude_half_span_deg() >= PLANE_LAT_LIMIT);
    }

    #[test]
    fn plane_zoom_out_stops_at_one_world_of_longitude() {
        let half_world = std::f64::consts::PI * EARTH_RADIUS;
        let aspect = 16.0 / 9.0;
        let mut camera = PlaneCamera::default();
        for _ in 0..200 {
            camera.zoom_wheel(-10.0);
            camera.clamp_height(aspect);
        }
        let (half_x, _) = camera.half_extent(aspect);
        assert!(
            (half_x - half_world).abs() < 1.0,
            "half width {half_x} should equal one world half width {half_world}"
        );
        assert_eq!(camera.center_lat, 0.0);

        // A viewport that is not wider than tall would need a taller eye than the
        // absolute ceiling to fit 360°, so it stops short of one world instead of
        // ever showing more than that.
        let tall = 0.6;
        let mut tall_camera = PlaneCamera::default();
        tall_camera.height = 1.0e9;
        tall_camera.clamp_height(tall);
        assert_eq!(tall_camera.height, PLANE_MAX_HEIGHT);
        let (half_x, _) = tall_camera.half_extent(tall);
        assert!(half_x < half_world);
    }

    #[test]
    fn plane_height_drag_is_exponential_and_clamped() {
        let mut camera = PlaneCamera::default();
        let start = camera.height;
        camera.drag_height(HEIGHT_DRAG_E_FOLD_PX);
        assert!((camera.height / start - std::f64::consts::E).abs() < 1e-9);
        camera.drag_height(-2.0 * HEIGHT_DRAG_E_FOLD_PX);
        assert!((camera.height / start - 1.0 / std::f64::consts::E).abs() < 1e-9);
        camera.drag_height(1.0e6);
        assert_eq!(camera.height, PLANE_MAX_HEIGHT);
        camera.drag_height(-1.0e6);
        assert_eq!(camera.height, PLANE_MIN_HEIGHT);
    }

    #[test]
    fn globe_height_drag_moves_the_orbit_between_its_limits() {
        let mut camera = GlobeCamera::default();
        let start = camera.altitude();
        camera.drag_height(HEIGHT_DRAG_E_FOLD_PX);
        assert!((camera.altitude() / start - std::f64::consts::E).abs() < 1e-6);
        camera.drag_height(-2.0 * HEIGHT_DRAG_E_FOLD_PX);
        assert!((camera.altitude() / start - 1.0 / std::f64::consts::E).abs() < 1e-6);
        camera.drag_height(1.0e6);
        assert!((camera.distance - GLOBE_MAX_DISTANCE).abs() < 1.0);
        camera.drag_height(-1.0e6);
        assert!((camera.altitude() - GLOBE_MIN_ALTITUDE).abs() < 1.0);
    }

    #[test]
    fn globe_zoom_at_the_cursor_keeps_the_point_under_it() {
        let ellipsoid = Ellipsoid::WGS84;
        let screen = [1600.0, 900.0];
        let aspect = 16.0 / 9.0;
        let cursor = [1043.0, 377.0];
        for lines in [1.0, 3.0, -2.0] {
            let mut camera = GlobeCamera::default();
            camera.yaw_deg = 118.0;
            camera.pitch_deg = 27.0;
            let anchor = camera
                .surface_point_at(cursor, screen, aspect, ellipsoid)
                .expect("the cursor looks at the globe");
            let before = camera
                .project_point(anchor, aspect, screen, ellipsoid)
                .expect("the anchor projects");
            assert!(
                (before[0] - cursor[0]).abs() < 0.5 && (before[1] - cursor[1]).abs() < 0.5,
                "the pick must round-trip: ({:.1},{:.1})",
                before[0],
                before[1]
            );
            camera.zoom_wheel_at(lines as f32, cursor, screen, aspect, ellipsoid);
            let after = camera
                .project_point(anchor, aspect, screen, ellipsoid)
                .expect("the anchor still projects");
            assert!(
                (after[0] - cursor[0]).abs() < 0.5 && (after[1] - cursor[1]).abs() < 0.5,
                "zoom {lines} moved the anchor to ({:.1},{:.1})",
                after[0],
                after[1]
            );
        }
    }

    #[test]
    fn globe_anchor_is_rejected_near_the_limb() {
        let ellipsoid = Ellipsoid::WGS84;
        let screen = [1600.0, 900.0];
        let aspect = 16.0 / 9.0;
        let camera = GlobeCamera::default();
        // Dead centre of the globe: the anchor is stable enough to pin.
        let centre = [800.0, 450.0];
        let anchor = camera
            .surface_point_at(centre, screen, aspect, ellipsoid)
            .expect("the centre looks at the globe");
        assert!(!camera.anchor_is_near_limb(anchor, ellipsoid));
        // 82% of the visible radius: pinning this would swing the aim by degrees
        // per zoom step, so the anchored path must refuse it.
        let near_limb = [520.0, 300.0];
        let anchor = camera
            .surface_point_at(near_limb, screen, aspect, ellipsoid)
            .expect("the limb still looks at the globe");
        assert!(camera.anchor_is_near_limb(anchor, ellipsoid));
    }

    #[test]
    fn orbit_drag_rate_is_calm() {
        let screen_height = 900.0;
        let mut camera = GlobeCamera::default();
        camera.yaw_deg = 0.0;
        let rate = camera.orbit_degrees_per_pixel(screen_height);
        camera.orbit_pixels(400.0, 0.0, screen_height);
        assert!(
            (camera.yaw_deg + 400.0 * rate).abs() < 1.0e-9,
            "a 400 px drag should turn {}°, not {}",
            400.0 * rate,
            camera.yaw_deg
        );
        assert!(
            (0.09..=0.13).contains(&rate),
            "the default 2.2 R view should turn about 0.11°/px, got {rate}"
        );
        let mut camera = GlobeCamera::default();
        camera.orbit_pixels(0.0, -10_000.0, screen_height);
        assert!(
            (camera.pitch_deg + 85.0).abs() < 1.0e-9,
            "pitch must stop at the pole instead of wrapping"
        );
    }

    #[test]
    fn orbit_rate_follows_the_eye_height() {
        let screen_height = 900.0;
        let mut camera = GlobeCamera::default();
        let far = camera.orbit_degrees_per_pixel(screen_height);
        camera.distance = EARTH_RADIUS * 1.2;
        let near = camera.orbit_degrees_per_pixel(screen_height);
        assert!(
            near < far * 0.5,
            "close to the surface one pixel is a smaller turn ({near} vs {far})"
        );
        camera.distance = EARTH_RADIUS * 1.0001;
        assert!(
            (camera.orbit_degrees_per_pixel(screen_height) - 0.01).abs() < 1.0e-9,
            "the 1:1 rate must be clamped at the low end"
        );
    }

    #[test]
    fn globe_plane_roundtrip_keeps_center() {
        let mut plane = PlaneCamera::default();
        plane.center_lon = 12.0;
        plane.center_lat = -33.0;
        let globe = GlobeCamera::from_plane(&plane);
        globe.apply_to_plane(&mut plane);
        assert!((plane.center_lon - 12.0).abs() < 1e-9);
        assert!((plane.center_lat + 33.0).abs() < 1e-9);
    }

    #[test]
    fn mode_switch_round_trip_keeps_the_zoom() {
        for height in [3_000_000.0, 9_000_000.0, 30_000_000.0] {
            let mut plane = PlaneCamera::default();
            plane.height = height;
            plane.center_lon = 121.0;
            plane.center_lat = 31.0;
            plane.clamp_center();
            let globe = GlobeCamera::from_plane(&plane);
            globe.apply_to_plane(&mut plane);
            assert!(
                (plane.height - height).abs() < 1.0,
                "2D height {height} came back as {}",
                plane.height
            );
            assert!((plane.center_lon - 121.0).abs() < 1.0e-9);
        }
    }

    #[test]
    fn globe_eye_is_above_the_surface() {
        let camera = GlobeCamera::default();
        let ellipsoid = Ellipsoid::WGS84;
        let eye = camera.eye_ecef(ellipsoid);
        let radius = (eye[0] * eye[0] + eye[1] * eye[1] + eye[2] * eye[2]).sqrt();
        assert!((radius - camera.distance).abs() < 30_000.0);
        assert!(radius > ellipsoid.min_radius());
    }

    #[test]
    fn frustum_keeps_the_globe_and_rejects_the_far_side() {
        let camera = GlobeCamera::default();
        let ellipsoid = Ellipsoid::WGS84;
        let view = camera.view(16.0 / 9.0, ellipsoid);
        let frustum = view.frustum();
        assert!(frustum.intersects_sphere(DVec3::ZERO, ellipsoid.min_radius() * 0.5));
        // The sub-camera surface patch is visible.
        let center = ellipsoid.surface(camera.yaw_deg, camera.pitch_deg);
        assert!(frustum.intersects_sphere(DVec3::from_array(center), 200_000.0));
        // A point far above the camera is outside the view frustum.
        let eye = view.eye_vec3();
        let above = eye + view.eye_vec3().normalize() * 10_000_000.0;
        assert!(!frustum.intersects_sphere(above, 10_000.0));
    }

    #[test]
    fn horizon_occluder_hides_the_far_side() {
        let camera = GlobeCamera::default();
        let ellipsoid = Ellipsoid::WGS84;
        let eye = DVec3::from_array(camera.eye_ecef(ellipsoid));
        let occluder = HorizonOccluder::new(eye, ellipsoid);
        let near = ellipsoid.surface(camera.yaw_deg, camera.pitch_deg);
        assert!(occluder.sphere_visible(DVec3::from_array(near), 100_000.0));
        let far = ellipsoid.surface(camera.yaw_deg + 180.0, -camera.pitch_deg);
        assert!(!occluder.sphere_visible(DVec3::from_array(far), 100_000.0));
        // The same result for a tile right at the antipode of the camera.
        let id = TileId::new(2, 0, 2);
        let b = crate::math::geo::tile_bounds(id);
        let c = ellipsoid.surface(b.center().0, b.center().1);
        assert!(!occluder.sphere_visible(DVec3::from_array(c), 300_000.0));
    }

    #[test]
    fn globe_view_at_the_equator_and_poles_is_finite() {
        // `pitch_deg == 0` used to put the radial up vector parallel to the view
        // direction, producing a NaN `look_at`. The north-tangent up fixes it.
        for pitch in [0.0, 0.5, -0.5, 85.0, -85.0] {
            let camera = GlobeCamera {
                yaw_deg: 0.0,
                pitch_deg: pitch,
                distance: EARTH_RADIUS * 3.0,
                fov_y_deg: 42.0,
            };
            let view = camera.view(16.0 / 9.0, Ellipsoid::WGS84);
            assert!(
                view.view_proj
                    .to_cols_array()
                    .iter()
                    .all(|value| value.is_finite()),
                "view matrix is not finite at pitch {pitch}"
            );
            assert!(view.eye.iter().all(|value| value.is_finite()));
        }
    }
}
