//! Plan geometry: points and simple polygons in metres.
//!
//! Lengths cross the module boundary as [`Metre`]/[`SquareMetre`]; the algorithms work on the
//! raw `f64` values inside.

// Geometry reads best in its usual notation: points a, b, c, d; edge counts n, i.
#![allow(clippy::many_single_char_names)]

use std::fmt;

use energybrain_core::units::{Metre, SquareMetre};

/// The smallest outline area accepted: anything smaller is a drawing mistake, not a room.
const MIN_AREA: f64 = 0.01;
/// Grid cells along the longer side when looking for a label point.
const LABEL_GRID: f64 = 40.0;
/// Label candidates this close to the deepest one count as equally deep.
const LABEL_TIE: f64 = 0.01;

/// A point on a storey, in metres: x grows to the right, y downwards (as on the drawing).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// Distance to the right of the storey's origin.
    pub x: Metre,
    /// Distance below the storey's origin.
    pub y: Metre,
}

impl Point {
    /// A point from raw metres.
    pub const fn new(x: f64, y: f64) -> Self {
        Self {
            x: Metre::new(x),
            y: Metre::new(y),
        }
    }

    const fn raw(self) -> (f64, f64) {
        (self.x.value(), self.y.value())
    }

    fn is_finite(self) -> bool {
        self.x.value().is_finite() && self.y.value().is_finite()
    }
}

/// Why an outline is not a usable room shape. Indices are positions in the outline as written
/// (0-based), after a closing point that repeats the first has been dropped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OutlineError {
    /// Fewer than three distinct points.
    #[error("needs at least 3 points")]
    TooFewPoints,
    /// A coordinate is NaN or infinite.
    #[error("point {index} is not a finite number")]
    NotFinite {
        /// The point.
        index: usize,
    },
    /// A point repeats the one before it.
    #[error("point {index} repeats the point before it")]
    Repeated {
        /// The repeating point.
        index: usize,
    },
    /// Two edges cross, touch or overlap. Edge `i` runs from point `i` to the next one.
    #[error("edge {first} ({first}→{}) crosses edge {second} ({second}→{})", first + 1, second + 1)]
    SelfIntersecting {
        /// The first edge.
        first: usize,
        /// The second edge.
        second: usize,
    },
    /// The enclosed area is too small to be a room.
    #[error("encloses less than {MIN_AREA} m²")]
    TooSmall,
}

/// A simple polygon (no crossing edges) with at least three points and a usable area. The
/// edge from the last point back to the first is implied.
#[derive(Debug, Clone, PartialEq)]
pub struct Polygon {
    points: Vec<Point>,
}

/// An axis-aligned box around a polygon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    /// Smallest x and y.
    pub min: Point,
    /// Largest x and y.
    pub max: Point,
}

impl Polygon {
    /// Validates an outline. A last point equal to the first (a closed outline) is dropped.
    pub fn new(mut points: Vec<Point>) -> Result<Self, OutlineError> {
        if let Some(index) = points.iter().position(|p| !p.is_finite()) {
            return Err(OutlineError::NotFinite { index });
        }
        if points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        if points.len() < 3 {
            return Err(OutlineError::TooFewPoints);
        }
        let n = points.len();
        if let Some(index) = (0..n).find(|&i| points[i] == points[(i + 1) % n]) {
            return Err(OutlineError::Repeated {
                index: (index + 1) % n,
            });
        }
        let edge = |i: usize| (points[i].raw(), points[(i + 1) % n].raw());
        for first in 0..n {
            // Adjacent edges share a point; they only collide if the second turns straight back.
            let (a, b) = edge(first);
            let (_, c) = edge((first + 1) % n);
            if cross(a, b, c) == 0.0 && dot(sub(b, a), sub(c, b)) < 0.0 {
                return Err(ordered(first, (first + 1) % n));
            }
            for second in first + 2..n {
                if first == 0 && second == n - 1 {
                    continue;
                }
                let (c, d) = edge(second);
                if segments_touch(a, b, c, d) {
                    return Err(OutlineError::SelfIntersecting { first, second });
                }
            }
        }
        let polygon = Self { points };
        if polygon.area().value() < MIN_AREA {
            return Err(OutlineError::TooSmall);
        }
        Ok(polygon)
    }

    /// The outline's points, in order.
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// The enclosed area.
    pub fn area(&self) -> SquareMetre {
        let twice: f64 = self
            .edges()
            .map(|((x1, y1), (x2, y2))| x1 * y2 - x2 * y1)
            .sum();
        SquareMetre::new(twice.abs() / 2.0)
    }

    /// Whether `p` is inside (even–odd rule). Points exactly on the outline may go either way.
    pub fn contains(&self, p: Point) -> bool {
        let (px, py) = p.raw();
        self.edges()
            .filter(|&((x1, y1), (x2, y2))| {
                (y1 > py) != (y2 > py) && px < x1 + (py - y1) * (x2 - x1) / (y2 - y1)
            })
            .count()
            % 2
            == 1
    }

    /// The distance from `p` to the nearest point of the outline.
    pub fn distance_to_outline(&self, p: Point) -> Metre {
        let p = p.raw();
        let nearest = self
            .edges()
            .map(|(a, b)| segment_distance(p, a, b))
            .fold(f64::INFINITY, f64::min);
        Metre::new(nearest)
    }

    /// A point well inside the outline, for its label and icons: of a 40 × 40 grid over the
    /// bounds, the points inside that are (within 1 cm) furthest from the outline, and of
    /// those the one nearest the centroid, so a rectangle gets its centre. The centroid when no
    /// grid point lands inside (a sliver).
    pub fn label_point(&self) -> Point {
        let Bounds { min, max } = self.bounds();
        let (x0, y0) = min.raw();
        let step = (max.x.value() - x0).max(max.y.value() - y0) / LABEL_GRID;
        let mut inside = Vec::new();
        let mut y = y0 + step / 2.0;
        while y < max.y.value() {
            let mut x = x0 + step / 2.0;
            while x < max.x.value() {
                let p = Point::new(x, y);
                if self.contains(p) {
                    inside.push((self.distance_to_outline(p).value(), p));
                }
                x += step;
            }
            y += step;
        }
        let centroid = self.centroid();
        let deepest = inside.iter().map(|&(d, _)| d).fold(0.0, f64::max);
        let (cx, cy) = centroid.raw();
        let off = |p: Point| (p.x.value() - cx).hypot(p.y.value() - cy);
        inside
            .into_iter()
            .filter(|&(d, _)| d >= deepest - LABEL_TIE)
            .map(|(_, p)| p)
            .min_by(|a, b| off(*a).total_cmp(&off(*b)))
            .unwrap_or(centroid)
    }

    /// The centre of mass of the enclosed area.
    pub fn centroid(&self) -> Point {
        let (mut cx, mut cy, mut twice) = (0.0, 0.0, 0.0);
        for ((x1, y1), (x2, y2)) in self.edges() {
            let c = x1 * y2 - x2 * y1;
            twice += c;
            cx += (x1 + x2) * c;
            cy += (y1 + y2) * c;
        }
        Point::new(cx / (3.0 * twice), cy / (3.0 * twice))
    }

    /// The smallest box holding every point.
    pub fn bounds(&self) -> Bounds {
        let (mut lo, mut hi) = (self.points[0].raw(), self.points[0].raw());
        for p in &self.points {
            let (x, y) = p.raw();
            lo = (lo.0.min(x), lo.1.min(y));
            hi = (hi.0.max(x), hi.1.max(y));
        }
        Bounds {
            min: Point::new(lo.0, lo.1),
            max: Point::new(hi.0, hi.1),
        }
    }

    fn edges(&self) -> impl Iterator<Item = ((f64, f64), (f64, f64))> + '_ {
        let n = self.points.len();
        (0..n).map(move |i| (self.points[i].raw(), self.points[(i + 1) % n].raw()))
    }
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}, {}]", self.x.value(), self.y.value())
    }
}

/// Edge `n - 1` and edge 0 are adjacent too; report the smaller index first.
fn ordered(a: usize, b: usize) -> OutlineError {
    OutlineError::SelfIntersecting {
        first: a.min(b),
        second: a.max(b),
    }
}

type Xy = (f64, f64);

fn sub(a: Xy, b: Xy) -> Xy {
    (a.0 - b.0, a.1 - b.1)
}

fn dot(a: Xy, b: Xy) -> f64 {
    a.0 * b.0 + a.1 * b.1
}

/// Twice the signed area of the triangle `a b c`: positive if `c` is left of `a → b`.
fn cross(a: Xy, b: Xy, c: Xy) -> f64 {
    let (u, v) = (sub(b, a), sub(c, a));
    u.0 * v.1 - u.1 * v.0
}

/// Whether `p`, known to be on the line through `a` and `b`, lies within the segment.
fn within(a: Xy, b: Xy, p: Xy) -> bool {
    p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1)
}

/// Whether segments `a b` and `c d` share at least one point.
fn segments_touch(a: Xy, b: Xy, c: Xy, d: Xy) -> bool {
    let (d1, d2) = (cross(c, d, a), cross(c, d, b));
    let (d3, d4) = (cross(a, b, c), cross(a, b, d));
    let opposite = |s: f64, t: f64| (s > 0.0 && t < 0.0) || (s < 0.0 && t > 0.0);
    if opposite(d1, d2) && opposite(d3, d4) {
        return true;
    }
    (d1 == 0.0 && within(c, d, a))
        || (d2 == 0.0 && within(c, d, b))
        || (d3 == 0.0 && within(a, b, c))
        || (d4 == 0.0 && within(a, b, d))
}

/// Distance from `p` to the segment `a b` (`a != b`: outlines have no repeated points).
fn segment_distance(p: Xy, a: Xy, b: Xy) -> f64 {
    let ab = sub(b, a);
    let t = (dot(sub(p, a), ab) / dot(ab, ab)).clamp(0.0, 1.0);
    let nearest = (a.0 + t * ab.0, a.1 + t * ab.1);
    let (dx, dy) = sub(p, nearest);
    dx.hypot(dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poly(points: &[(f64, f64)]) -> Result<Polygon, OutlineError> {
        Polygon::new(points.iter().map(|&(x, y)| Point::new(x, y)).collect())
    }

    /// 2 × 3 m rectangle.
    fn rect() -> Polygon {
        poly(&[(0.0, 0.0), (2.0, 0.0), (2.0, 3.0), (0.0, 3.0)]).unwrap()
    }

    /// An L: 4 × 1 along the top, 1 × 3 down the left side.
    fn ell() -> Polygon {
        poly(&[
            (0.0, 0.0),
            (4.0, 0.0),
            (4.0, 1.0),
            (1.0, 1.0),
            (1.0, 3.0),
            (0.0, 3.0),
        ])
        .unwrap()
    }

    #[test]
    fn area_of_simple_shapes() {
        assert_eq!(rect().area(), SquareMetre::new(6.0));
        assert_eq!(ell().area(), SquareMetre::new(6.0));
        // Clockwise or not, the area is positive.
        let ccw = poly(&[(0.0, 3.0), (2.0, 3.0), (2.0, 0.0), (0.0, 0.0)]).unwrap();
        assert_eq!(ccw.area(), SquareMetre::new(6.0));
    }

    #[test]
    fn a_closing_point_is_dropped() {
        let closed = poly(&[(0.0, 0.0), (2.0, 0.0), (2.0, 3.0), (0.0, 3.0), (0.0, 0.0)]).unwrap();
        assert_eq!(closed, rect());
        assert_eq!(closed.points().len(), 4);
    }

    #[test]
    fn rejects_bad_outlines() {
        assert_eq!(poly(&[]), Err(OutlineError::TooFewPoints));
        assert_eq!(poly(&[(0.0, 0.0)]), Err(OutlineError::TooFewPoints));
        assert_eq!(
            poly(&[(0.0, 0.0), (1.0, 0.0), (0.0, 0.0)]),
            Err(OutlineError::TooFewPoints)
        );
        assert_eq!(
            poly(&[(0.0, 0.0), (f64::NAN, 0.0), (1.0, 1.0)]),
            Err(OutlineError::NotFinite { index: 1 })
        );
        assert_eq!(
            poly(&[(0.0, 0.0), (1.0, f64::INFINITY), (1.0, 1.0)]),
            Err(OutlineError::NotFinite { index: 1 })
        );
        assert_eq!(
            poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 0.0), (1.0, 1.0)]),
            Err(OutlineError::Repeated { index: 2 })
        );
        // Tiny triangle.
        assert_eq!(
            poly(&[(0.0, 0.0), (0.1, 0.0), (0.0, 0.1)]),
            Err(OutlineError::TooSmall)
        );
    }

    #[test]
    fn rejects_crossing_edges() {
        // A bow tie: edges 0 and 2 cross.
        assert_eq!(
            poly(&[(0.0, 0.0), (2.0, 2.0), (2.0, 0.0), (0.0, 2.0)]),
            Err(OutlineError::SelfIntersecting {
                first: 0,
                second: 2
            })
        );
        // A point touching a non-adjacent edge.
        assert_eq!(
            poly(&[(0.0, 0.0), (4.0, 0.0), (4.0, 2.0), (2.0, 0.0), (0.0, 2.0)]),
            Err(OutlineError::SelfIntersecting {
                first: 0,
                second: 2
            })
        );
        // Collinear points that turn straight back: edges 1 and 2 overlap.
        assert_eq!(
            poly(&[(0.0, 0.0), (2.0, 0.0), (1.0, 0.0), (1.0, 1.0)]),
            Err(OutlineError::SelfIntersecting {
                first: 0,
                second: 1
            })
        );
        // The closing edge runs back over the first edge: edge 1 starts on it.
        assert_eq!(
            poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (2.0, 0.0)]),
            Err(OutlineError::SelfIntersecting {
                first: 1,
                second: 3
            })
        );
        // Straight-on collinear points are fine.
        assert!(poly(&[(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (2.0, 1.0)]).is_ok());
    }

    #[test]
    fn error_messages() {
        let msg = |e: OutlineError| e.to_string();
        assert_eq!(msg(OutlineError::TooFewPoints), "needs at least 3 points");
        assert_eq!(
            msg(OutlineError::NotFinite { index: 2 }),
            "point 2 is not a finite number"
        );
        assert_eq!(
            msg(OutlineError::Repeated { index: 1 }),
            "point 1 repeats the point before it"
        );
        assert_eq!(
            msg(OutlineError::SelfIntersecting {
                first: 0,
                second: 2
            }),
            "edge 0 (0→1) crosses edge 2 (2→3)"
        );
        assert_eq!(msg(OutlineError::TooSmall), "encloses less than 0.01 m²");
    }

    #[test]
    fn segments() {
        let t = |a, b, c, d| segments_touch(a, b, c, d);
        // Proper crossing; parallel; collinear but apart; collinear overlap; end on segment.
        assert!(t((0.0, 0.0), (2.0, 2.0), (0.0, 2.0), (2.0, 0.0)));
        assert!(!t((0.0, 0.0), (2.0, 0.0), (0.0, 1.0), (2.0, 1.0)));
        assert!(!t((0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (3.0, 0.0)));
        assert!(t((0.0, 0.0), (2.0, 0.0), (1.0, 0.0), (3.0, 0.0)));
        assert!(t((0.0, 0.0), (2.0, 0.0), (1.0, 0.0), (1.0, 5.0)));
        assert!(t((1.0, 0.0), (1.0, 5.0), (0.0, 0.0), (2.0, 0.0)));
        assert!(t((0.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (0.0, 0.0)));
        // Lines cross, segments don't.
        assert!(!t((0.0, 0.0), (1.0, 1.0), (3.0, 0.0), (2.0, 1.0)));
        assert!(!t((0.0, 0.0), (1.0, 1.0), (0.0, 3.0), (3.0, 0.0)));
    }

    #[test]
    fn containment_and_distance() {
        let l = ell();
        assert!(l.contains(Point::new(0.5, 2.0)));
        assert!(l.contains(Point::new(3.0, 0.5)));
        assert!(!l.contains(Point::new(2.0, 2.0)));
        assert!(!l.contains(Point::new(-1.0, 0.5)));
        assert!(!l.contains(Point::new(5.0, 0.5)));
        assert_eq!(l.distance_to_outline(Point::new(0.5, 2.0)), Metre::new(0.5));
        assert_eq!(l.distance_to_outline(Point::new(2.0, 2.0)), Metre::new(1.0));
        // Nearest to a corner.
        assert_eq!(l.distance_to_outline(Point::new(7.0, 5.0)), Metre::new(5.0));
    }

    #[test]
    fn label_points_sit_well_inside() {
        assert_eq!(rect().centroid(), Point::new(1.0, 1.5));
        // A 40 × 40 grid over a 2 × 3 box: cells of 7.5 cm, the centre is a cell corner.
        let p = rect().label_point();
        assert!(
            (p.x.value() - 1.0).abs() < 0.04 && (p.y.value() - 1.5).abs() < 0.04,
            "{p}"
        );
        // The L's centroid is in its corner, outside; the label goes into an arm.
        let l = ell();
        assert!(!l.contains(l.centroid()));
        let p = l.label_point();
        assert!(l.contains(p), "{p}");
        assert!(l.distance_to_outline(p) >= Metre::new(0.45), "{p}");
        // A sliver no grid point lands in falls back to its centroid.
        let sliver = poly(&[(0.0, 0.0), (10.0, 0.0), (10.0, 0.002)]).unwrap();
        assert_eq!(sliver.label_point(), sliver.centroid());
    }

    #[test]
    fn bounds_and_display() {
        let b = ell().bounds();
        assert_eq!(b.min, Point::new(0.0, 0.0));
        assert_eq!(b.max, Point::new(4.0, 3.0));
        let shifted = poly(&[(5.0, 2.0), (6.0, 1.0), (7.0, 4.0)]).unwrap();
        assert_eq!(
            shifted.bounds(),
            Bounds {
                min: Point::new(5.0, 1.0),
                max: Point::new(7.0, 4.0)
            }
        );
        assert_eq!(Point::new(2.5, 0.0).to_string(), "[2.5, 0]");
    }
}
