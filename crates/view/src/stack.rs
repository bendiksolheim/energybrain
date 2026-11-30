//! The geometry of the stacked house view (PLAN.md §12): storeys as slabs one above the other,
//! seen in perspective from one corner of the drawing.
//!
//! Plan coordinates are metres with y growing downwards, like the drawing; `z` is the height
//! above the bottom storey's floor. [`Camera::project`] maps them to a flat picture whose y
//! also grows downwards (unscaled; [`Fit`] maps it to the view box).

use std::fmt::Write;

use energybrain_house::View;

/// How steeply the camera looks down, in degrees above the horizon.
pub const TILT_DEGREES: f64 = 30.0;
/// Empty space between one storey's walls and the next storey's floor, in metres.
pub const GAP: f64 = 3.5;
/// Height of the (low) walls drawn on every indoor room edge, in metres.
pub const WALL: f64 = 0.5;
/// Thickness of a storey's slab, in metres.
pub const SLAB: f64 = 0.22;
/// The camera's distance from the house's centre, in multiples of the house's size. Smaller is
/// a stronger perspective; this is the mockup's "60 %".
pub const DISTANCE: f64 = 3.1;

/// The height of storey `index`'s floor (0 = the bottom storey).
pub fn floor_height(index: usize) -> f64 {
    // Storey counts are tiny; the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    let index = index as f64;
    index * (GAP + WALL)
}

/// The camera: turned so the chosen corner of the drawing faces the viewer, tilted down by
/// [`TILT_DEGREES`], at [`DISTANCE`] times the house's size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    centre: (f64, f64),
    yaw: (f64, f64),
    tilt: (f64, f64),
    distance: f64,
}

impl Camera {
    /// A camera for a house whose plan spans `min`..`max` (metres) with `storeys` storeys.
    pub fn new(view: View, min: (f64, f64), max: (f64, f64), storeys: usize) -> Self {
        // The angle that turns the chosen corner towards the viewer (the viewer looks from
        // +y after turning; the drawing's bottom right is +x, +y).
        let yaw = match view {
            View::Se => 45.0_f64,
            View::Ne => 135.0,
            View::Nw => 225.0,
            View::Sw => 315.0,
        }
        .to_radians();
        let tilt = TILT_DEGREES.to_radians();
        let size = (max.0 - min.0).hypot(max.1 - min.1) + floor_height(storeys);
        Self {
            centre: (f64::midpoint(min.0, max.0), f64::midpoint(min.1, max.1)),
            yaw: (yaw.cos(), yaw.sin()),
            tilt: (tilt.cos(), tilt.sin()),
            distance: DISTANCE * size,
        }
    }

    /// The point turned about the centre: (across, towards the viewer).
    fn turn(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.centre.0, y - self.centre.1);
        let (cos, sin) = self.yaw;
        (dx * cos - dy * sin, dx * sin + dy * cos)
    }

    /// How near a plan point is to the viewer (larger is nearer): the order to draw in.
    pub fn nearness(&self, x: f64, y: f64) -> f64 {
        self.turn(x, y).1
    }

    /// The point in the picture.
    pub fn project(&self, x: f64, y: f64, z: f64) -> (f64, f64) {
        let (across, near) = self.turn(x, y);
        let (cos, sin) = self.tilt;
        let depth = self.distance - near * cos - z * sin;
        let scale = self.distance / depth;
        (across * scale, (near * sin - z * cos) * scale)
    }
}

/// Maps picture coordinates to a view box `WIDTH` wide, with a margin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    min: (f64, f64),
    scale: f64,
    /// The view box's height.
    pub height: f64,
}

impl Fit {
    /// The view box's width.
    pub const WIDTH: f64 = 1000.0;
    /// Space kept free around the picture, in view-box units.
    pub const MARGIN: f64 = 10.0;

    /// A fit for every point in `points` (at least one).
    pub fn new(points: impl IntoIterator<Item = (f64, f64)>) -> Self {
        let (mut lo, mut hi) = (
            (f64::INFINITY, f64::INFINITY),
            (f64::NEG_INFINITY, f64::NEG_INFINITY),
        );
        for (x, y) in points {
            lo = (lo.0.min(x), lo.1.min(y));
            hi = (hi.0.max(x), hi.1.max(y));
        }
        let scale = (Self::WIDTH - 2.0 * Self::MARGIN) / (hi.0 - lo.0);
        Self {
            min: lo,
            scale,
            height: ((hi.1 - lo.1) * scale + 2.0 * Self::MARGIN).round(),
        }
    }

    /// The point in view-box units.
    pub fn units(&self, p: (f64, f64)) -> (f64, f64) {
        (
            (p.0 - self.min.0) * self.scale + Self::MARGIN,
            (p.1 - self.min.1) * self.scale + Self::MARGIN,
        )
    }

    /// The point in percent of the view box, to 0.1 %.
    pub fn percent(&self, p: (f64, f64)) -> (f64, f64) {
        let (x, y) = self.units(p);
        let pct = |v: f64, of: f64| (v / of * 1000.0).round() / 10.0;
        (pct(x, Self::WIDTH), pct(y, self.height))
    }
}

/// How far `p` is from the polygon's outline going left/right and up/down: the half-width and
/// half-height of the largest box centred on `p` along those two lines. `p` is inside.
pub fn room_around(polygon: &[(f64, f64)], p: (f64, f64)) -> (f64, f64) {
    let mut across = f64::INFINITY;
    let mut down = f64::INFINITY;
    for (i, &a) in polygon.iter().enumerate() {
        let b = polygon[(i + 1) % polygon.len()];
        // Where the edge crosses the horizontal line through p.
        if (a.1 > p.1) != (b.1 > p.1) {
            let x = a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1);
            across = across.min((x - p.0).abs());
        }
        // Where it crosses the vertical line.
        if (a.0 > p.0) != (b.0 > p.0) {
            let y = a.1 + (p.0 - a.0) * (b.1 - a.1) / (b.0 - a.0);
            down = down.min((y - p.1).abs());
        }
    }
    (across, down)
}

/// `M x y L x y … Z` in whole view-box units.
pub fn path(points: impl IntoIterator<Item = (f64, f64)>) -> String {
    let mut d = String::new();
    for (i, (x, y)) in points.into_iter().enumerate() {
        let command = if i == 0 { "M" } else { "L" };
        // Writing to a `String` cannot fail.
        let _ = write!(d, "{command}{x:.0} {y:.0}");
    }
    d.push('Z');
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn storeys_sit_one_above_the_other() {
        assert!((floor_height(0)).abs() < 1e-12);
        assert!((floor_height(2) - 8.0).abs() < 1e-12);
    }

    #[test]
    fn the_chosen_corner_is_nearest_and_upper_storeys_higher() {
        // A 10 × 4 m plan.
        let corners = [
            (View::Se, (10.0, 4.0)),
            (View::Sw, (0.0, 4.0)),
            (View::Ne, (10.0, 0.0)),
            (View::Nw, (0.0, 0.0)),
        ];
        for (view, corner) in corners {
            let camera = Camera::new(view, (0.0, 0.0), (10.0, 4.0), 2);
            let nearest = [(0.0, 0.0), (10.0, 0.0), (0.0, 4.0), (10.0, 4.0)]
                .into_iter()
                .max_by(|a, b| {
                    camera
                        .nearness(a.0, a.1)
                        .total_cmp(&camera.nearness(b.0, b.1))
                })
                .unwrap();
            assert_eq!(nearest, corner, "{view:?}");
            // The nearest corner is lowest in the picture; a storey up is higher.
            let (_, y) = camera.project(corner.0, corner.1, 0.0);
            let (_, up) = camera.project(corner.0, corner.1, floor_height(1));
            assert!(up < y);
        }
        // The centre at floor level projects to the origin.
        let camera = Camera::new(View::Se, (0.0, 0.0), (10.0, 4.0), 1);
        assert!(close(camera.project(5.0, 2.0, 0.0), (0.0, 0.0)));
    }

    #[test]
    fn perspective_makes_far_things_smaller() {
        let camera = Camera::new(View::Se, (0.0, 0.0), (10.0, 10.0), 1);
        // A 1 m edge across the view, near and far.
        let width = |x: f64, y: f64| {
            let a = camera.project(x, y, 0.0);
            let b = camera.project(x + 0.5_f64.sqrt(), y - 0.5_f64.sqrt(), 0.0);
            (a.0 - b.0).hypot(a.1 - b.1)
        };
        assert!(width(9.0, 9.0) > width(1.0, 1.0));
    }

    #[test]
    fn fitting_to_the_view_box() {
        let fit = Fit::new([(-5.0, -1.0), (5.0, 1.0)]);
        // 980 units for 10 m: 98 per metre, so 2 m is 196 + margins.
        assert!((fit.height - 216.0).abs() < 1e-9);
        assert!(close(fit.units((-5.0, -1.0)), (10.0, 10.0)));
        assert!(close(fit.units((5.0, 1.0)), (990.0, 206.0)));
        assert_eq!(fit.percent((0.0, 0.0)), (50.0, 50.0));
    }

    #[test]
    fn room_around_a_point() {
        let l = [
            (0.0, 0.0),
            (4.0, 0.0),
            (4.0, 1.0),
            (1.0, 1.0),
            (1.0, 3.0),
            (0.0, 3.0),
        ];
        assert!(close(room_around(&l, (0.5, 0.5)), (0.5, 0.5)));
        assert!(close(room_around(&l, (3.0, 0.5)), (1.0, 0.5)));
        assert!(close(room_around(&l, (0.5, 2.0)), (0.5, 1.0)));
    }

    #[test]
    fn paths() {
        assert_eq!(path([(0.4, 1.6), (10.0, 2.0)]), "M0 2L10 2Z");
    }
}
