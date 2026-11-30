//! The house plan on the front page (PLAN.md §12): every storey as a panel, rooms as SVG
//! paths, floors tinting their room, other devices as icons at the room's label point or at
//! their own position.
//!
//! The geometry ([`PlanView`]) only changes when a new plan is uploaded; the colours come from
//! the live status ([`DeviceChip`]s) through [`room_state`] and [`device_state`].

use std::fmt::Write;

use energybrain_house::{House, Point};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::fmt::{LocalClock, short_date};
use crate::history::{DeviceKind, Site};
use crate::status::{DeviceChip, DeviceState};

/// Plans larger than this are refused (the example is 3 KB).
pub const MAX_PLAN_BYTES: usize = 256 * 1024;

/// Space around each storey's rooms, in metres, so outlines and labels at the edge aren't cut.
const MARGIN: f64 = 0.25;
/// View-box units per metre (centimetres).
const UNITS: f64 = 100.0;

/// The whole plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanView {
    /// Storeys, in the plan's order.
    pub storeys: Vec<StoreyView>,
}

/// One storey: an SVG of `width` × `height` view-box units (cm) holding the rooms, with labels
/// and icons laid over it in percent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreyView {
    /// Storey id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// View-box width.
    pub width: f64,
    /// View-box height.
    pub height: f64,
    /// Rooms, in the plan's order.
    pub rooms: Vec<RoomView>,
    /// Devices drawn at their own position.
    pub pins: Vec<Pin>,
}

/// One room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomView {
    /// Room id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// SVG path data in view-box units.
    pub path: String,
    /// An outdoor area (drawn dashed).
    pub outdoor: bool,
    /// The floors heating this room (device ids): they tint it.
    pub floors: Vec<String>,
    /// Label point, percent of the storey's width.
    pub left: f64,
    /// Label point, percent of the storey's height.
    pub top: f64,
    /// Other devices in the room without their own position, shown under its name.
    pub icons: Vec<Icon>,
}

/// A device drawn as an icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Icon {
    /// Device id.
    pub device: String,
    /// Display name.
    pub name: String,
    /// Its kind (picks the symbol).
    pub kind: DeviceKind,
}

/// An icon at a device's own position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    /// The device.
    pub icon: Icon,
    /// Percent of the storey's width.
    pub left: f64,
    /// Percent of the storey's height.
    pub top: f64,
}

/// Maps a storey's metres to its view box.
struct Frame {
    origin: (f64, f64),
    size: (f64, f64),
}

impl Frame {
    fn units(&self, p: Point) -> (f64, f64) {
        (
            (p.x.value() - self.origin.0) * UNITS,
            (p.y.value() - self.origin.1) * UNITS,
        )
    }

    /// Percent of the width and height, to 0.1 %.
    fn percent(&self, p: Point) -> (f64, f64) {
        let (x, y) = self.units(p);
        let pct = |v: f64, of: f64| (v / of * 1000.0).round() / 10.0;
        (pct(x, self.size.0), pct(y, self.size.1))
    }
}

/// The plan as the page draws it, with the configured devices in their rooms. Placements in
/// rooms the plan doesn't have are left out (the upload page warns about them); a floor
/// always tints its whole room, even with a `position`.
pub fn plan_view(house: &House, site: &Site) -> PlanView {
    let mut storeys: Vec<StoreyView> = house
        .storeys()
        .iter()
        .map(|storey| {
            let frame = frame(storey);
            let rooms = storey
                .rooms
                .iter()
                .map(|room| {
                    let (left, top) = frame.percent(room.outline.label_point());
                    RoomView {
                        id: room.id.to_string(),
                        name: room.name.clone(),
                        path: path(&frame, room.outline.points()),
                        outdoor: room.outdoor,
                        floors: Vec::new(),
                        left,
                        top,
                        icons: Vec::new(),
                    }
                })
                .collect();
            StoreyView {
                id: storey.id.to_string(),
                name: storey.name.clone(),
                width: frame.size.0,
                height: frame.size.1,
                rooms,
                pins: Vec::new(),
            }
        })
        .collect();
    for placement in &site.placements {
        let Some(device) = site.devices.iter().find(|d| d.id == placement.device) else {
            continue;
        };
        let Some((s, r)) = house.storeys().iter().enumerate().find_map(|(s, storey)| {
            storey
                .rooms
                .iter()
                .position(|room| room.id == placement.room)
                .map(|r| (s, r))
        }) else {
            continue;
        };
        let icon = Icon {
            device: device.id.to_string(),
            name: device.name.clone(),
            kind: device.kind,
        };
        let storey = &mut storeys[s];
        match (device.kind, placement.position) {
            (DeviceKind::Floor, _) => storey.rooms[r].floors.push(icon.device),
            (DeviceKind::EvCharger | DeviceKind::Monitor, None) => storey.rooms[r].icons.push(icon),
            (DeviceKind::EvCharger | DeviceKind::Monitor, Some(at)) => {
                let (left, top) = frame(&house.storeys()[s]).percent(at);
                storey.pins.push(Pin { icon, left, top });
            }
        }
    }
    PlanView { storeys }
}

/// The storey's rooms' bounds plus the margin.
fn frame(storey: &energybrain_house::Storey) -> Frame {
    let (mut lo, mut hi) = (
        (f64::INFINITY, f64::INFINITY),
        (f64::NEG_INFINITY, f64::NEG_INFINITY),
    );
    for room in &storey.rooms {
        let b = room.outline.bounds();
        lo = (lo.0.min(b.min.x.value()), lo.1.min(b.min.y.value()));
        hi = (hi.0.max(b.max.x.value()), hi.1.max(b.max.y.value()));
    }
    let size = |from: f64, to: f64| ((to - from + 2.0 * MARGIN) * UNITS).round();
    Frame {
        origin: (lo.0 - MARGIN, lo.1 - MARGIN),
        size: (size(lo.0, hi.0), size(lo.1, hi.1)),
    }
}

/// `M x y L x y … Z` in whole view-box units.
fn path(frame: &Frame, points: &[Point]) -> String {
    let mut d = String::new();
    for (i, p) in points.iter().enumerate() {
        let (x, y) = frame.units(*p);
        let command = if i == 0 { "M" } else { "L" };
        // Writing to a `String` cannot fail.
        let _ = write!(d, "{command}{x:.0} {y:.0}");
    }
    d.push('Z');
    d
}

/// A stored plan, as the editor needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    /// Increases with every upload.
    pub id: i64,
    /// When it was uploaded.
    pub at: Timestamp,
    /// The file's text.
    pub text: String,
}

/// What a plan's text would look like on the front page, and what is wrong with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanCheck {
    /// Why the plan can't be used at all (it can't be saved).
    pub error: Option<String>,
    /// What looks wrong but can be saved.
    pub warnings: Vec<String>,
    /// Devices on the plan, in configuration order.
    pub placed: Vec<Placed>,
    /// Devices without a `room` (only in the device list).
    pub unplaced: Vec<String>,
    /// The plan as the front page would draw it.
    pub preview: Option<PlanView>,
}

/// A device and where the plan puts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placed {
    /// Device name.
    pub device: String,
    /// Room name.
    pub room: String,
    /// Storey name.
    pub storey: String,
}

/// The plan editor: the text to edit (the latest upload, or the example's layout for a first
/// one), when it was saved, and its check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEditor {
    /// The plan's text (empty before the first upload).
    pub text: String,
    /// "Version 3, saved Sat 28 20:31", or `None` before the first upload.
    pub saved: Option<String>,
    /// The text's check.
    pub check: PlanCheck,
}

/// Checks a plan's text against the configured devices. Returns the parsed plan too when it
/// can be saved.
pub fn check_plan(text: &str, site: &Site) -> (PlanCheck, Option<House>) {
    let mut check = PlanCheck {
        error: None,
        warnings: Vec::new(),
        placed: Vec::new(),
        unplaced: site
            .devices
            .iter()
            .filter(|d| site.placements.iter().all(|p| p.device != d.id))
            .map(|d| d.name.clone())
            .collect(),
        preview: None,
    };
    if text.len() > MAX_PLAN_BYTES {
        check.error = Some(format!(
            "the plan is {} KB; at most {} KB is accepted",
            text.len() / 1024,
            MAX_PLAN_BYTES / 1024
        ));
        return (check, None);
    }
    let house = match energybrain_house::parse(text) {
        Ok(house) => house,
        Err(e) => {
            check.error = Some(e.to_string());
            return (check, None);
        }
    };
    check.warnings = house
        .warnings(&site.placements)
        .iter()
        .map(ToString::to_string)
        .collect();
    check.placed = site
        .placements
        .iter()
        .filter_map(|p| {
            let device = site.devices.iter().find(|d| d.id == p.device)?;
            let (storey, room) = house.room(&p.room)?;
            Some(Placed {
                device: device.name.clone(),
                room: room.name.clone(),
                storey: storey.name.clone(),
            })
        })
        .collect();
    check.preview = Some(plan_view(&house, site));
    (check, Some(house))
}

/// The editor for the latest upload (`None`: nothing uploaded yet).
pub fn plan_editor(latest: Option<Upload>, site: &Site) -> PlanEditor {
    let Some(upload) = latest else {
        return PlanEditor {
            text: String::new(),
            saved: None,
            check: PlanCheck {
                error: Some("no plan yet: choose a house.toml file".to_owned()),
                ..check_plan("", site).0
            },
        };
    };
    let tz = site.calendar.time_zone();
    let clock = LocalClock::of(tz, &[upload.at]);
    let day = short_date(site.calendar.local_date(upload.at));
    PlanEditor {
        saved: Some(format!(
            "Version {}, saved {day} {}",
            upload.id,
            clock.hm(upload.at.as_second())
        )),
        check: check_plan(&upload.text, site).0,
        text: upload.text,
    }
}

/// A device's state in the live status (idle if the status doesn't have it).
pub fn device_state(chips: &[DeviceChip], device: &str) -> DeviceState {
    chips
        .iter()
        .find(|c| c.id == device)
        .map_or(DeviceState::Idle, |c| c.state)
}

/// The tint of a room: the most notable state of its floors (shed, then overridden, then
/// drawing, then idle); `None` for a room without floors.
pub fn room_state(room: &RoomView, chips: &[DeviceChip]) -> Option<DeviceState> {
    room.floors
        .iter()
        .map(|f| device_state(chips, f))
        .max_by_key(|s| rank(*s))
}

fn rank(s: DeviceState) -> u8 {
    match s {
        DeviceState::Idle => 0,
        DeviceState::Drawing => 1,
        DeviceState::Overridden => 2,
        DeviceState::Shed => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::fixtures;

    const EXAMPLE: &str = include_str!("../../../config/house.example.toml");

    fn plan() -> PlanView {
        plan_view(
            &energybrain_house::parse(EXAMPLE).unwrap(),
            &fixtures::site(),
        )
    }

    #[test]
    fn plan_view_json() {
        insta::assert_snapshot!(serde_json::to_string_pretty(&plan()).unwrap());
    }

    #[test]
    fn devices_go_where_they_are_placed() {
        let p = plan();
        let room = |id: &str| {
            p.storeys
                .iter()
                .flat_map(|s| &s.rooms)
                .find(|r| r.id == id)
                .unwrap()
        };
        assert_eq!(room("bathroom").floors, ["bathroom"]);
        assert_eq!(room("basement").floors, ["basement"]);
        // The monitor sits in its room; the car has its own position.
        assert_eq!(room("laundry").icons[0].device, "heat_pump");
        assert_eq!(room("laundry").icons[0].kind, DeviceKind::Monitor);
        let ground = &p.storeys[1];
        assert_eq!(ground.pins.len(), 1);
        assert_eq!(ground.pins[0].icon.device, "car");
        // 14 m + margins wide, 9 m + margins high; the car at 12.5 m, 8 m.
        assert_eq!((ground.width, ground.height), (1450.0, 950.0));
        assert_eq!((ground.pins[0].left, ground.pins[0].top), (87.9, 86.8));
        assert!(room("driveway").outdoor);
        assert_eq!(room("bathroom").path, "M325 675L625 675L625 925L325 925Z");
        // The bathroom's label is within a grid cell (7.5 cm) of its centre (32.8 %, 84.2 %).
        assert_eq!((room("bathroom").left, room("bathroom").top), (32.5, 84.1));
    }

    #[test]
    fn placements_without_a_device_or_room_are_left_out() {
        let house = energybrain_house::parse(EXAMPLE).unwrap();
        let mut site = fixtures::site();
        site.placements = vec![
            fixtures::placement("nobody", "bathroom", None),
            fixtures::placement("bathroom", "attic", None),
            // A floor with a position still tints its room.
            fixtures::placement("basement", "laundry", Some(Point::new(7.0, 1.0))),
        ];
        let p = plan_view(&house, &site);
        let rooms: Vec<_> = p.storeys.iter().flat_map(|s| &s.rooms).collect();
        let tinted: Vec<_> = rooms
            .iter()
            .filter(|r| !r.floors.is_empty())
            .map(|r| (r.id.as_str(), r.floors.clone()))
            .collect();
        assert_eq!(tinted, [("laundry", vec!["basement".to_owned()])]);
        assert!(rooms.iter().all(|r| r.icons.is_empty()));
        assert!(p.storeys.iter().all(|s| s.pins.is_empty()));
    }

    #[test]
    fn checking_a_plan() {
        let site = fixtures::site();
        let (check, house) = check_plan(EXAMPLE, &site);
        assert!(house.is_some());
        assert_eq!(check.error, None);
        assert_eq!(check.warnings, Vec::<String>::new());
        assert_eq!(check.unplaced, Vec::<String>::new());
        assert_eq!(
            check.placed[0],
            Placed {
                device: "Bathroom".into(),
                room: "Bathroom".into(),
                storey: "Ground floor".into(),
            }
        );
        assert_eq!(check.placed.len(), 4);
        assert_eq!(check.preview, Some(plan()));

        // A device in a missing room is a warning and isn't placed; one without a room is
        // listed; a placement of an unknown device is ignored.
        let mut site = fixtures::site();
        site.placements = vec![
            fixtures::placement("bathroom", "attic", None),
            fixtures::placement("nobody", "bathroom", None),
            fixtures::placement("car", "driveway", None),
        ];
        let (check, _) = check_plan(EXAMPLE, &site);
        assert_eq!(
            check.warnings,
            ["device bathroom: the plan has no room attic"]
        );
        assert_eq!(
            check.placed,
            [Placed {
                device: "Car".into(),
                room: "Driveway".into(),
                storey: "Ground floor".into(),
            }]
        );
        assert_eq!(check.unplaced, ["Basement", "Heat pump"]);

        let (check, house) = check_plan("[[storey]]\nid = \"g\"", &fixtures::site());
        assert!(house.is_none());
        assert_eq!(
            check.error.as_deref(),
            Some("storey[0].room: at least one [[storey.room]] is required")
        );
        assert_eq!(check.preview, None);
        let huge = "#".repeat(MAX_PLAN_BYTES + 1);
        assert_eq!(
            check_plan(&huge, &fixtures::site()).0.error.as_deref(),
            Some("the plan is 256 KB; at most 256 KB is accepted")
        );
    }

    #[test]
    fn the_editor_starts_from_the_latest_upload() {
        let site = fixtures::site();
        let empty = plan_editor(None, &site);
        assert_eq!(empty.text, "");
        assert_eq!(empty.saved, None);
        assert_eq!(
            empty.check.error.as_deref(),
            Some("no plan yet: choose a house.toml file")
        );
        let upload = Upload {
            id: 3,
            at: fixtures::ts("2026-11-28T19:31:00Z"),
            text: EXAMPLE.to_owned(),
        };
        let editor = plan_editor(Some(upload), &site);
        assert_eq!(
            editor.saved.as_deref(),
            Some("Version 3, saved Sat 28 20:31")
        );
        assert_eq!(editor.text, EXAMPLE);
        assert_eq!(editor.check, check_plan(EXAMPLE, &site).0);
    }

    fn chip(id: &str, state: DeviceState) -> DeviceChip {
        DeviceChip {
            id: id.to_owned(),
            name: id.to_owned(),
            kind: "floor".to_owned(),
            state,
            label: String::new(),
            setpoint: None,
            base: None,
            power: String::new(),
            excluded: false,
        }
    }

    #[test]
    fn rooms_take_their_most_notable_floor_state() {
        use DeviceState::{Drawing, Idle, Overridden, Shed};
        let mut room = plan().storeys[1].rooms[0].clone();
        assert_eq!(room_state(&room, &[]), None);
        room.floors = vec!["a".into(), "b".into()];
        let chips = |a, b| [chip("a", a), chip("b", b)];
        assert_eq!(room_state(&room, &chips(Idle, Idle)), Some(Idle));
        assert_eq!(room_state(&room, &chips(Idle, Drawing)), Some(Drawing));
        assert_eq!(
            room_state(&room, &chips(Overridden, Drawing)),
            Some(Overridden)
        );
        assert_eq!(room_state(&room, &chips(Overridden, Shed)), Some(Shed));
        // A device the status doesn't know (yet) counts as idle.
        assert_eq!(room_state(&room, &[chip("a", Idle)]), Some(Idle));
        assert_eq!(device_state(&[chip("a", Shed)], "a"), Shed);
        assert_eq!(device_state(&[], "a"), Idle);
    }
}
