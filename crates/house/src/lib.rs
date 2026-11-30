//! The house plan (PLAN.md §12): storeys of rooms drawn as polygons in metres, read from a
//! `house.toml` written by the house-plan skill. Every storey shares one origin and they are
//! listed bottom to top, so the front page can draw them as a stack.
//!
//! [`parse`] rejects what can't be drawn ([`HouseError`]); [`House::warnings`] lists what can
//! be drawn but looks wrong ([`Warning`]): an outline that doesn't match the area printed on
//! the drawing, overlapping rooms, a device placed in a room that doesn't exist.

pub mod geometry;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use energybrain_core::ids::DeviceId;
use energybrain_core::units::{Metre, SquareMetre};
use serde::Deserialize;

pub use geometry::{Bounds, OutlineError, Point, Polygon};

/// How far the outline's area may be from `area_m2` before it is a warning (fraction).
const AREA_TOLERANCE: f64 = 0.1;
/// Rooms may overlap this much (shared walls drawn twice) before it is a warning.
const OVERLAP_TOLERANCE: f64 = 0.05;
/// Grid step of the overlap check. Together with the tolerance it flags overlaps deeper than
/// about 15 cm and never ones shallower than 10 cm.
const OVERLAP_STEP: f64 = 0.05;

/// Why an id was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// The id is empty.
    #[error("must not be empty")]
    Empty,
    /// The id contains a character outside `[a-z0-9_-]`.
    #[error("{id:?} may only contain a-z, 0-9, '_' and '-'")]
    InvalidChar {
        /// The rejected id.
        id: String,
    },
}

macro_rules! plan_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        ///
        /// Lower-case ASCII letters, digits, `_` and `-` only (like device ids). Cheap to clone.
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Arc<str>);

        impl $name {
            /// Validates and wraps an id.
            pub fn new(id: &str) -> Result<Self, IdError> {
                if id.is_empty() {
                    return Err(IdError::Empty);
                }
                let valid =
                    |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
                if !id.chars().all(valid) {
                    return Err(IdError::InvalidChar { id: id.to_owned() });
                }
                Ok(Self(Arc::from(id)))
            }

            /// The id as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

plan_id!(
    /// A storey's id, unique among the storeys.
    StoreyId
);
plan_id!(
    /// A room's id, unique across the whole house: devices refer to it with `room = "…"`.
    RoomId
);

/// Why a plan was rejected.
#[derive(Debug, thiserror::Error)]
pub enum HouseError {
    /// Not valid TOML, or a key that doesn't belong.
    #[error("{0}")]
    Toml(#[from] toml::de::Error),
    /// A value that can't be used, at `key` (e.g. `storey[0].room[2].outline`).
    #[error("{key}: {reason}")]
    Invalid {
        /// Where.
        key: String,
        /// Why.
        reason: String,
    },
}

fn invalid(key: impl Into<String>, reason: impl Into<String>) -> HouseError {
    HouseError::Invalid {
        key: key.into(),
        reason: reason.into(),
    }
}

/// A validated plan: at least one storey, each with at least one room, ids unique.
#[derive(Debug, Clone, PartialEq)]
pub struct House {
    storeys: Vec<Storey>,
    view: View,
    default_storey: usize,
}

/// The corner of the drawing the house is seen from (the drawing's top is taken as north).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum View {
    /// From the top right.
    Ne,
    /// From the top left.
    Nw,
    /// From the bottom right.
    #[default]
    Se,
    /// From the bottom left.
    Sw,
}

/// One storey. All storeys share one coordinate system, so they line up when stacked.
#[derive(Debug, Clone, PartialEq)]
pub struct Storey {
    /// Id.
    pub id: StoreyId,
    /// Display name.
    pub name: String,
    /// Rooms, in file order.
    pub rooms: Vec<Room>,
}

/// One room (or outdoor area).
#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    /// Id.
    pub id: RoomId,
    /// Display name.
    pub name: String,
    /// The room's shape.
    pub outline: Polygon,
    /// The area printed on the drawing, if the file gives one.
    pub printed_area: Option<SquareMetre>,
    /// Drawn as an outdoor area (driveway, terrace).
    pub outdoor: bool,
}

/// Where a device is drawn: in a room, optionally at a point (metres on that room's storey).
/// Comes from the device's `room`/`position` keys in the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The device.
    pub device: DeviceId,
    /// Its room.
    pub room: RoomId,
    /// Its own position, instead of the room's centre.
    pub position: Option<Point>,
}

/// Something that can be drawn but probably isn't what the drawing shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Warning {
    /// The outline's area is more than 10 % off the area printed on the drawing.
    AreaMismatch {
        /// The room.
        room: RoomId,
        /// The outline's area.
        drawn: SquareMetre,
        /// `area_m2`.
        printed: SquareMetre,
    },
    /// Two rooms on one storey overlap by more than a shared wall.
    Overlap {
        /// The room listed first.
        first: RoomId,
        /// The room listed later.
        second: RoomId,
    },
    /// A device is placed in a room the plan doesn't have.
    UnknownRoom {
        /// The device.
        device: DeviceId,
        /// The missing room.
        room: RoomId,
    },
    /// A device's position lies outside its room.
    PositionOutside {
        /// The device.
        device: DeviceId,
        /// Its room.
        room: RoomId,
        /// The position.
        position: Point,
    },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AreaMismatch {
                room,
                drawn,
                printed,
            } => write!(
                f,
                "room {room}: the outline encloses {:.1} m², the drawing says {:.1} m²",
                drawn.value(),
                printed.value()
            ),
            Self::Overlap { first, second } => {
                write!(f, "rooms {first} and {second} overlap")
            }
            Self::UnknownRoom { device, room } => {
                write!(f, "device {device}: the plan has no room {room}")
            }
            Self::PositionOutside {
                device,
                room,
                position,
            } => write!(
                f,
                "device {device}: position {position} is outside room {room}"
            ),
        }
    }
}

impl House {
    /// The storeys, bottom to top (file order).
    pub fn storeys(&self) -> &[Storey] {
        &self.storeys
    }

    /// Where the house is seen from.
    pub fn view(&self) -> View {
        self.view
    }

    /// The index of the storey shown first: the one marked `default`, else the bottom one.
    pub fn default_storey(&self) -> usize {
        self.default_storey
    }

    /// A room by id, with its storey.
    pub fn room(&self, id: &RoomId) -> Option<(&Storey, &Room)> {
        self.storeys
            .iter()
            .find_map(|s| s.rooms.iter().find(|r| &r.id == id).map(|r| (s, r)))
    }

    /// What looks wrong in the plan and in the devices' placements, in file order (area and
    /// overlap per storey), then placement order.
    pub fn warnings(&self, placements: &[Placement]) -> Vec<Warning> {
        let mut warnings = Vec::new();
        for storey in &self.storeys {
            for room in &storey.rooms {
                let drawn = room.outline.area();
                if let Some(printed) = room.printed_area
                    && (drawn.value() - printed.value()).abs() > AREA_TOLERANCE * printed.value()
                {
                    warnings.push(Warning::AreaMismatch {
                        room: room.id.clone(),
                        drawn,
                        printed,
                    });
                }
            }
            for (i, first) in storey.rooms.iter().enumerate() {
                for second in &storey.rooms[i + 1..] {
                    if overlap(&first.outline, &second.outline) {
                        warnings.push(Warning::Overlap {
                            first: first.id.clone(),
                            second: second.id.clone(),
                        });
                    }
                }
            }
        }
        for p in placements {
            match (self.room(&p.room), p.position) {
                (None, _) => warnings.push(Warning::UnknownRoom {
                    device: p.device.clone(),
                    room: p.room.clone(),
                }),
                (Some((_, room)), Some(position)) if !room.outline.contains(position) => {
                    warnings.push(Warning::PositionOutside {
                        device: p.device.clone(),
                        room: p.room.clone(),
                        position,
                    });
                }
                (Some(_), _) => {}
            }
        }
        warnings
    }
}

/// Whether two outlines share a point that is well inside both (grid over their common box).
fn overlap(a: &Polygon, b: &Polygon) -> bool {
    let (ba, bb) = (a.bounds(), b.bounds());
    let lo = (
        ba.min.x.value().max(bb.min.x.value()),
        ba.min.y.value().max(bb.min.y.value()),
    );
    let hi = (
        ba.max.x.value().min(bb.max.x.value()),
        ba.max.y.value().min(bb.max.y.value()),
    );
    let deep = |poly: &Polygon, p: Point| {
        poly.contains(p) && poly.distance_to_outline(p) > Metre::new(OVERLAP_TOLERANCE)
    };
    let mut y = lo.1 + OVERLAP_STEP / 2.0;
    while y < hi.1 {
        let mut x = lo.0 + OVERLAP_STEP / 2.0;
        while x < hi.0 {
            let probe = Point::new(x, y);
            if deep(a, probe) && deep(b, probe) {
                return true;
            }
            x += OVERLAP_STEP;
        }
        y += OVERLAP_STEP;
    }
    false
}

/// Parses and validates `house.toml`.
pub fn parse(text: &str) -> Result<House, HouseError> {
    let raw: RawHouse = toml::from_str(text)?;
    raw.validate()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHouse {
    #[serde(default)]
    view: View,
    #[serde(default, rename = "storey")]
    storeys: Vec<RawStorey>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStorey {
    id: String,
    name: Option<String>,
    #[serde(default)]
    default: bool,
    #[serde(default, rename = "room")]
    rooms: Vec<RawRoom>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoom {
    id: String,
    name: Option<String>,
    outline: Vec<[f64; 2]>,
    area_m2: Option<f64>,
    #[serde(default)]
    outdoor: bool,
}

impl RawHouse {
    fn validate(self) -> Result<House, HouseError> {
        if self.storeys.is_empty() {
            return Err(invalid("storey", "at least one [[storey]] is required"));
        }
        let mut storey_ids = BTreeMap::new();
        let mut room_ids = BTreeMap::new();
        let mut storeys = Vec::new();
        let mut default_storey = None;
        for (i, s) in self.storeys.into_iter().enumerate() {
            let at = format!("storey[{i}]");
            if s.default {
                if let Some(other) = default_storey {
                    return Err(invalid(
                        format!("{at}.default"),
                        format!("only one storey can be the default (also storey[{other}])"),
                    ));
                }
                default_storey = Some(i);
            }
            let id =
                StoreyId::new(&s.id).map_err(|e| invalid(format!("{at}.id"), e.to_string()))?;
            if let Some(other) = storey_ids.insert(id.clone(), at.clone()) {
                return Err(invalid(
                    format!("{at}.id"),
                    format!("duplicate id {:?} (also {other})", s.id),
                ));
            }
            if s.rooms.is_empty() {
                return Err(invalid(
                    format!("{at}.room"),
                    "at least one [[storey.room]] is required",
                ));
            }
            let mut rooms = Vec::new();
            for (j, r) in s.rooms.into_iter().enumerate() {
                let at = format!("{at}.room[{j}]");
                let room = r.validate(&at)?;
                if let Some(other) = room_ids.insert(room.id.clone(), at.clone()) {
                    return Err(invalid(
                        format!("{at}.id"),
                        format!("duplicate id {:?} (also {other})", room.id.as_str()),
                    ));
                }
                rooms.push(room);
            }
            storeys.push(Storey {
                name: s.name.unwrap_or_else(|| s.id.clone()),
                id,
                rooms,
            });
        }
        Ok(House {
            storeys,
            view: self.view,
            default_storey: default_storey.unwrap_or(0),
        })
    }
}

impl RawRoom {
    fn validate(self, at: &str) -> Result<Room, HouseError> {
        let id = RoomId::new(&self.id).map_err(|e| invalid(format!("{at}.id"), e.to_string()))?;
        let points = self
            .outline
            .iter()
            .map(|&[x, y]| Point::new(x, y))
            .collect();
        let outline =
            Polygon::new(points).map_err(|e| invalid(format!("{at}.outline"), e.to_string()))?;
        let printed_area = self
            .area_m2
            .map(|a| {
                if a.is_finite() && a > 0.0 {
                    Ok(SquareMetre::new(a))
                } else {
                    Err(invalid(
                        format!("{at}.area_m2"),
                        "must be a positive number",
                    ))
                }
            })
            .transpose()?;
        Ok(Room {
            name: self.name.unwrap_or_else(|| self.id.clone()),
            id,
            outline,
            printed_area,
            outdoor: self.outdoor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/house.example.toml");

    fn err(text: &str) -> String {
        parse(text).unwrap_err().to_string()
    }

    fn room(id: &str) -> RoomId {
        RoomId::new(id).unwrap()
    }

    fn device(id: &str) -> DeviceId {
        DeviceId::new(id).unwrap()
    }

    const ONE_ROOM: &str = r#"
        [[storey]]
        id = "ground"
        [[storey.room]]
        id = "hall"
        outline = [[0, 0], [2, 0], [2, 3], [0, 3]]
    "#;

    #[test]
    fn parses_the_example_house() {
        let house = parse(EXAMPLE).unwrap();
        let ids: Vec<_> = house.storeys().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["basement", "ground", "guest"]);
        assert_eq!(house.view(), View::Se);
        assert_eq!(house.default_storey(), 1);
        let (storey, bath) = house.room(&room("bathroom")).unwrap();
        assert_eq!(storey.name, "Ground floor");
        assert_eq!(bath.name, "Bathroom");
        assert_eq!(bath.printed_area, Some(SquareMetre::new(7.5)));
        assert!(!bath.outdoor);
        assert!(house.room(&room("driveway")).unwrap().1.outdoor);
        assert_eq!(house.room(&room("attic")), None);
        assert_eq!(house.warnings(&[]), Vec::<Warning>::new());
    }

    #[test]
    fn names_default_to_ids_and_integers_are_metres() {
        let house = parse(ONE_ROOM).unwrap();
        let s = &house.storeys()[0];
        assert_eq!(s.name, "ground");
        assert_eq!(s.rooms[0].name, "hall");
        assert_eq!(s.rooms[0].outline.area(), SquareMetre::new(6.0));
        assert_eq!(s.rooms[0].printed_area, None);
        // No `view` or `default`: seen from the south-east, the bottom storey first.
        assert_eq!(house.view(), View::Se);
        assert_eq!(house.default_storey(), 0);
    }

    #[test]
    fn rejects_bad_toml_and_unknown_keys() {
        assert!(err("floors = []").contains("unknown field `floors`"));
        // The format isn't versioned: a `version` key is just unknown.
        assert!(err("version = 1").contains("unknown field `version`"));
        assert!(err("view = ").contains("TOML parse error"));
        assert!(err("view = \"n\"").contains("unknown variant `n`"));
    }

    #[test]
    fn view_and_default_storey() {
        let two = |view: &str, a: &str, b: &str| {
            format!(
                "{view}\n[[storey]]\nid = \"a\"\n{a}\n[[storey.room]]\nid = \"r1\"\n\
                 outline = [[0, 0], [2, 0], [2, 3]]\n\
                 [[storey]]\nid = \"b\"\n{b}\n[[storey.room]]\nid = \"r2\"\n\
                 outline = [[0, 0], [2, 0], [2, 3]]"
            )
        };
        let house = parse(&two("view = \"nw\"", "", "default = true")).unwrap();
        assert_eq!((house.view(), house.default_storey()), (View::Nw, 1));
        for (text, view) in [("ne", View::Ne), ("sw", View::Sw), ("se", View::Se)] {
            let house = parse(&two(&format!("view = \"{text}\""), "default = false", "")).unwrap();
            assert_eq!((house.view(), house.default_storey()), (view, 0));
        }
        assert_eq!(
            err(&two("", "default = true", "default = true")),
            "storey[1].default: only one storey can be the default (also storey[0])"
        );
    }

    #[test]
    fn rejects_structural_mistakes() {
        assert_eq!(err(""), "storey: at least one [[storey]] is required");
        assert_eq!(
            err("[[storey]]\nid = \"g\""),
            "storey[0].room: at least one [[storey.room]] is required"
        );
        let with = |storey: &str, room: &str| {
            format!(
                "[[storey]]\n{storey}\n[[storey.room]]\n{room}\n\
                 outline = [[0, 0], [2, 0], [2, 3]]"
            )
        };
        assert_eq!(
            err(&with("id = \"Ground\"", "id = \"a\"")),
            r#"storey[0].id: "Ground" may only contain a-z, 0-9, '_' and '-'"#
        );
        assert_eq!(
            err(&with("id = \"g\"", "id = \"\"")),
            "storey[0].room[0].id: must not be empty"
        );
        assert_eq!(
            err(&with("id = \"g\"", "id = \"a\"\narea_m2 = 0")),
            "storey[0].room[0].area_m2: must be a positive number"
        );
        assert_eq!(
            err(&with("id = \"g\"", "id = \"a\"\narea_m2 = nan")),
            "storey[0].room[0].area_m2: must be a positive number"
        );
        assert_eq!(
            err("[[storey]]\nid = \"g\"\n[[storey.room]]\nid = \"a\"\n\
                 outline = [[0, 0], [1, 0]]"),
            "storey[0].room[0].outline: needs at least 3 points"
        );
        assert!(
            err(&with("id = \"g\"", "id = \"a\"\ncolour = \"red\""))
                .contains("unknown field `colour`")
        );
    }

    #[test]
    fn rejects_duplicate_ids() {
        let twice = format!("{ONE_ROOM}\n[[storey]]\nid = \"ground\"");
        assert_eq!(
            err(&twice),
            r#"storey[1].id: duplicate id "ground" (also storey[0])"#
        );
        let room_twice = format!(
            "{ONE_ROOM}\n[[storey]]\nid = \"upper\"\n[[storey.room]]\nid = \"hall\"\n\
             outline = [[0, 0], [2, 0], [2, 3]]"
        );
        assert_eq!(
            err(&room_twice),
            r#"storey[1].room[0].id: duplicate id "hall" (also storey[0].room[0])"#
        );
    }

    /// The skill's format reference (skills/house-plan) must describe what this crate reads.
    #[test]
    fn the_skills_format_reference_matches() {
        let reference = include_str!("../../../skills/house-plan/reference/format.md");
        assert!(reference.starts_with("# house.toml\n"));
        let block = reference
            .split("```toml\n")
            .nth(1)
            .and_then(|b| b.split("```").next())
            .unwrap();
        let house = parse(block).unwrap();
        assert_eq!(house.storeys()[0].rooms[0].id.as_str(), "bathroom");
        assert_eq!(house.warnings(&[]), Vec::<Warning>::new());
    }

    #[test]
    fn ids() {
        assert_eq!(StoreyId::new("g").unwrap().to_string(), "g");
        assert_eq!(room("hall-1").to_string(), "hall-1");
        assert_eq!(room("hall-1").as_str(), "hall-1");
        assert_eq!(RoomId::new(""), Err(IdError::Empty));
        assert_eq!(StoreyId::new(""), Err(IdError::Empty));
        assert_eq!(
            RoomId::new("a b"),
            Err(IdError::InvalidChar { id: "a b".into() })
        );
    }

    /// Two rooms side by side on one storey; `second` is shifted by `dx`.
    fn pair(dx: f64, area: f64) -> House {
        parse(&format!(
            "[[storey]]\nid = \"g\"\n\
             [[storey.room]]\nid = \"a\"\noutline = [[0, 0], [2, 0], [2, 2], [0, 2]]\n\
             area_m2 = {area}\n\
             [[storey.room]]\nid = \"b\"\noutline = [[{}, 0], [{}, 0], [{}, 2], [{}, 2]]",
            2.0 + dx,
            4.0 + dx,
            4.0 + dx,
            2.0 + dx
        ))
        .unwrap()
    }

    #[test]
    fn area_and_overlap_warnings() {
        // A shared wall, and a wall drawn 8 cm twice: fine.
        assert_eq!(pair(0.0, 4.0).warnings(&[]), Vec::<Warning>::new());
        assert_eq!(pair(-0.08, 4.2).warnings(&[]), Vec::<Warning>::new());
        // 30 cm deep: an overlap.
        let overlap = Warning::Overlap {
            first: room("a"),
            second: room("b"),
        };
        assert_eq!(overlap.to_string(), "rooms a and b overlap");
        assert_eq!(pair(-0.3, 4.0).warnings(&[]), [overlap]);
        // Apart: their boxes don't even meet.
        assert_eq!(pair(1.0, 4.0).warnings(&[]), Vec::<Warning>::new());
        let mismatch = Warning::AreaMismatch {
            room: room("a"),
            drawn: SquareMetre::new(4.0),
            printed: SquareMetre::new(4.5),
        };
        assert_eq!(
            mismatch.to_string(),
            "room a: the outline encloses 4.0 m², the drawing says 4.5 m²"
        );
        assert_eq!(pair(0.0, 4.5).warnings(&[]), [mismatch]);
        assert_eq!(pair(0.0, 3.5).warnings(&[]).len(), 1);
    }

    #[test]
    fn placement_warnings() {
        let house = parse(ONE_ROOM).unwrap();
        let place = |room_id: &str, position| Placement {
            device: device("floor"),
            room: room(room_id),
            position,
        };
        let ok = [
            place("hall", None),
            place("hall", Some(Point::new(1.0, 1.0))),
        ];
        assert_eq!(house.warnings(&ok), Vec::<Warning>::new());
        let bad = [
            place("attic", None),
            place("hall", Some(Point::new(5.0, 1.0))),
        ];
        let warnings = house.warnings(&bad);
        let text: Vec<_> = warnings.iter().map(ToString::to_string).collect();
        assert_eq!(
            text,
            [
                "device floor: the plan has no room attic",
                "device floor: position [5, 1] is outside room hall",
            ]
        );
    }
}
