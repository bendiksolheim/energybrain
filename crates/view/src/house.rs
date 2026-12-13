//! The house plan on the front page: the storeys as a stack of slabs seen in
//! perspective from one corner ([`crate::stack`]), rooms as SVG paths, floors tinting their
//! room, other devices as icons at the room's label point or at their own position. The page
//! shows one storey solid and the others faded, and switches between them.
//!
//! The geometry ([`PlanView`]) only changes when a new plan is uploaded; the colours come from
//! the live status ([`DeviceChip`]s) through [`room_state`] and [`device_state`].

use std::collections::BTreeMap;

use energybrain_house::{House, Point, Room, RoomId};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::fmt::{LocalClock, short_date};
use crate::history::{DeviceKind, Site};
use crate::stack::{Camera, Fit, SLAB, WALL, floor_height, path, room_around};
use crate::status::{DeviceChip, DeviceState};

/// Plans larger than this are refused (the example is 3 KB).
pub const MAX_PLAN_BYTES: usize = 256 * 1024;

/// Plan widths (CSS px) at which a room's name may start to show; the page hides names in
/// narrower plans with container queries. A name that needs more than the last never shows.
pub const NAME_WIDTHS: [u32; 6] = [0, 400, 560, 720, 900, 1200];
/// About how wide a room name's characters are (11 px system font), and its padding.
const CHAR_PX: f64 = 6.0;
const NAME_PAD_PX: f64 = 8.0;
/// Height a label needs: a name alone, or a name above icons.
const NAME_PX: f64 = 16.0;
const NAME_AND_ICONS_PX: f64 = 40.0;

/// The whole plan: one SVG of `width` × `height` view-box units holding every storey, with
/// labels and icons laid over it in percent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanView {
    /// View-box width.
    pub width: f64,
    /// View-box height.
    pub height: f64,
    /// Storeys, bottom to top (the order they are drawn in).
    pub storeys: Vec<StoreyView>,
    /// The storey shown first (index into `storeys`).
    pub default_storey: usize,
}

/// One storey: its slab, rooms and walls, each drawn in this order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreyView {
    /// Storey id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The slab's edges, as one SVG path.
    pub slab: String,
    /// Rooms, in the plan's order.
    pub rooms: Vec<RoomView>,
    /// The low walls on indoor rooms' edges, far to near.
    pub walls: Vec<String>,
    /// Devices drawn at their own position.
    pub pins: Vec<Pin>,
    /// The storey's vertical middle (halfway between its highest and lowest point), in percent
    /// of the view box's height: the page shifts the stack to put the selected storey's middle
    /// in the middle of the box.
    pub middle: f64,
}

/// One room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomView {
    /// Room id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// SVG path data in view-box units: the room's floor.
    pub path: String,
    /// An outdoor area (drawn dashed, without walls).
    pub outdoor: bool,
    /// The floors heating this room (device ids): they tint it.
    pub floors: Vec<String>,
    /// Label point, percent of the plan's width.
    pub left: f64,
    /// Label point, percent of the plan's height.
    pub top: f64,
    /// The narrowest plan width (one of [`NAME_WIDTHS`]) at which the name fits in the room;
    /// `None`: the room is always too small for it.
    pub name_from: Option<u32>,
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
    /// Percent of the plan's width.
    pub left: f64,
    /// Percent of the plan's height.
    pub top: f64,
}

/// What the configured devices put in each room.
#[derive(Default)]
struct Contents {
    floors: Vec<String>,
    icons: Vec<Icon>,
    pins: Vec<(Icon, Point)>,
}

/// The plan as the page draws it, with the configured devices in their rooms. Placements in
/// rooms the plan doesn't have are left out (the upload page warns about them); a floor
/// always tints its whole room, even with a `position`.
pub fn plan_view(house: &House, site: &Site) -> PlanView {
    let mut contents: BTreeMap<RoomId, Contents> = BTreeMap::new();
    for placement in &site.placements {
        let Some(device) = site.devices.iter().find(|d| d.id == placement.device) else {
            continue;
        };
        if house.room(&placement.room).is_none() {
            continue;
        }
        let icon = Icon {
            device: device.id.to_string(),
            name: device.name.clone(),
            kind: device.kind,
        };
        let room = contents.entry(placement.room.clone()).or_default();
        match (device.kind, placement.position) {
            (DeviceKind::Floor, _) => room.floors.push(icon.device),
            (DeviceKind::HeatPump | DeviceKind::EvCharger | DeviceKind::Monitor, None) => {
                room.icons.push(icon);
            }
            (DeviceKind::HeatPump | DeviceKind::EvCharger | DeviceKind::Monitor, Some(at)) => {
                room.pins.push((icon, at));
            }
        }
    }

    let camera = camera(house);
    let storeys: Vec<_> = house
        .storeys()
        .iter()
        .enumerate()
        .map(|(i, storey)| Scene::of(&camera, &storey.rooms, floor_height(i)))
        .collect();
    let fit = Fit::new(storeys.iter().flat_map(Scene::points));
    let storeys = house
        .storeys()
        .iter()
        .zip(storeys)
        .map(|(storey, scene)| {
            let z = scene.z;
            let (top, bottom) = scene
                .points()
                .map(|p| fit.units(p).1)
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), y| {
                    (lo.min(y), hi.max(y))
                });
            let middle = (f64::midpoint(top, bottom) / fit.height * 1000.0).round() / 10.0;
            let mut pins = Vec::new();
            let rooms = storey
                .rooms
                .iter()
                .zip(scene.floors)
                .map(|(room, floor)| {
                    let inside = contents.remove(&room.id).unwrap_or_default();
                    for (icon, at) in inside.pins {
                        let (left, top) =
                            fit.percent(camera.project(at.x.value(), at.y.value(), z));
                        pins.push(Pin { icon, left, top });
                    }
                    room_view(room, &floor, &fit, &camera, z, inside.floors, inside.icons)
                })
                .collect();
            StoreyView {
                id: storey.id.to_string(),
                name: storey.name.clone(),
                slab: scene
                    .slab
                    .into_iter()
                    .map(|face| path(face.into_iter().map(|p| fit.units(p))))
                    .collect(),
                rooms,
                walls: scene
                    .walls
                    .into_iter()
                    .map(|face| path(face.into_iter().map(|p| fit.units(p))))
                    .collect(),
                pins,
                middle,
            }
        })
        .collect();
    PlanView {
        width: Fit::WIDTH,
        height: fit.height,
        storeys,
        default_storey: house.default_storey(),
    }
}

/// The camera for the whole house: every storey shares one origin.
fn camera(house: &House) -> Camera {
    let (mut lo, mut hi) = (
        (f64::INFINITY, f64::INFINITY),
        (f64::NEG_INFINITY, f64::NEG_INFINITY),
    );
    for room in house.storeys().iter().flat_map(|s| &s.rooms) {
        let b = room.outline.bounds();
        lo = (lo.0.min(b.min.x.value()), lo.1.min(b.min.y.value()));
        hi = (hi.0.max(b.max.x.value()), hi.1.max(b.max.y.value()));
    }
    Camera::new(house.view(), lo, hi, house.storeys().len())
}

type Face = Vec<(f64, f64)>;

/// One storey in picture coordinates, before fitting.
struct Scene {
    z: f64,
    /// Each room's floor, in the plan's order.
    floors: Vec<Face>,
    slab: Vec<Face>,
    walls: Vec<Face>,
}

impl Scene {
    fn of(camera: &Camera, rooms: &[Room], z: f64) -> Self {
        let at = |p: Point, z: f64| camera.project(p.x.value(), p.y.value(), z);
        // Every indoor edge once (rooms sharing a wall share its corners), far to near.
        let mut edges: BTreeMap<_, (Point, Point)> = BTreeMap::new();
        for room in rooms.iter().filter(|r| !r.outdoor) {
            let points = room.outline.points();
            for (i, &a) in points.iter().enumerate() {
                let b = points[(i + 1) % points.len()];
                let (ka, kb) = (corner_key(a), corner_key(b));
                edges.entry((ka.min(kb), ka.max(kb))).or_insert((a, b));
            }
        }
        let mut edges: Vec<_> = edges.into_values().collect();
        let nearness = |(a, b): &(Point, Point)| {
            camera.nearness(
                f64::midpoint(a.x.value(), b.x.value()),
                f64::midpoint(a.y.value(), b.y.value()),
            )
        };
        edges.sort_by(|e, f| nearness(e).total_cmp(&nearness(f)));
        let face = |(a, b): &(Point, Point), from: f64, to: f64| {
            vec![at(*a, from), at(*b, from), at(*b, to), at(*a, to)]
        };
        Self {
            z,
            floors: rooms
                .iter()
                .map(|r| r.outline.points().iter().map(|&p| at(p, z)).collect())
                .collect(),
            // One SVG path holds the whole slab, so its faces must all wind the same way: with
            // the default `nonzero` fill, overlapping faces of opposite winding cancel out and
            // leave holes in the slab's edge.
            slab: edges
                .iter()
                .map(|e| clockwise(face(e, z, z - SLAB)))
                .collect(),
            walls: edges.iter().map(|e| face(e, z, z + WALL)).collect(),
        }
    }

    fn points(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        self.floors
            .iter()
            .chain(&self.slab)
            .chain(&self.walls)
            .flatten()
            .copied()
    }
}

/// `face` wound clockwise on screen (y grows downwards): positive shoelace area.
fn clockwise(mut face: Face) -> Face {
    if shoelace(&face) < 0.0 {
        face.reverse();
    }
    face
}

/// Twice the signed area of a polygon, positive when it winds clockwise on screen.
fn shoelace(face: &[(f64, f64)]) -> f64 {
    face.iter()
        .zip(face.iter().cycle().skip(1))
        .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
        .sum()
}

/// A corner's key for finding walls drawn by two rooms: whole centimetres. Plans are tens of
/// metres (validated finite), far within `i64`.
#[allow(clippy::cast_possible_truncation)]
fn corner_key(p: Point) -> (i64, i64) {
    (
        (p.x.value() * 100.0).round() as i64,
        (p.y.value() * 100.0).round() as i64,
    )
}

fn room_view(
    room: &Room,
    floor: &[(f64, f64)],
    fit: &Fit,
    camera: &Camera,
    z: f64,
    floors: Vec<String>,
    icons: Vec<Icon>,
) -> RoomView {
    let label = room.outline.label_point();
    let label = camera.project(label.x.value(), label.y.value(), z);
    let (left, top) = fit.percent(label);
    let floor: Vec<_> = floor.iter().map(|&p| fit.units(p)).collect();
    let (across, down) = room_around(&floor, fit.units(label));
    // The label needs `px` in a room `2 × units` wide: the plan must be `px × WIDTH / (2 ×
    // units)` px wide.
    let need = |px: f64, units: f64| px * Fit::WIDTH / (2.0 * units);
    // Character counts of names are tiny; the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    let name_px = room.name.chars().count() as f64 * CHAR_PX + NAME_PAD_PX;
    let height_px = if icons.is_empty() {
        NAME_PX
    } else {
        NAME_AND_ICONS_PX
    };
    let width = need(name_px, across).max(need(height_px, down));
    RoomView {
        id: room.id.to_string(),
        name: room.name.clone(),
        path: path(floor),
        outdoor: room.outdoor,
        floors,
        left,
        top,
        name_from: NAME_WIDTHS
            .into_iter()
            .find(|&w| width <= f64::from(w.max(300))),
        icons,
    }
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
pub(crate) mod tests {
    use super::*;
    use crate::history::fixtures;

    const EXAMPLE: &str = include_str!("../../../docs/house.example.toml");

    pub(crate) fn example_plan() -> PlanView {
        plan()
    }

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
    fn slab_faces_all_wind_clockwise() {
        // Faces of opposite winding in the one slab path would cancel out where they overlap.
        let house = energybrain_house::parse(EXAMPLE).unwrap();
        let camera = camera(&house);
        for (i, storey) in house.storeys().iter().enumerate() {
            let scene = Scene::of(&camera, &storey.rooms, floor_height(i));
            assert!(scene.slab.iter().all(|f| shoelace(f) > 0.0));
        }
        let square = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        assert_eq!(shoelace(&square), 2.0);
        let mut reversed = square.clone();
        reversed.reverse();
        assert_eq!(clockwise(reversed), square);
        assert_eq!(clockwise(square.clone()), square);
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
        assert!(room("driveway").outdoor);
        // The example says so: seen from the south-east, the ground floor first.
        assert_eq!(p.default_storey, 1);
        assert_eq!(p.width, 1000.0);
        // Three storeys of a 14 × 9 m house, stacked, are about as tall as they are wide.
        assert_eq!(p.height, 905.0);
        assert_eq!((ground.pins[0].left, ground.pins[0].top), (69.8, 85.1));
        // Seen from a corner, the rectangular bathroom is a rhombus, nearer edges larger.
        assert_eq!(room("bathroom").path, "M287 495L434 566L301 627L153 554Z");
        assert_eq!((room("bathroom").left, room("bathroom").top), (29.2, 61.7));
        // Every indoor edge has a wall, once: shared walls with the same corners count once,
        // the outdoor driveway has none.
        let walls: Vec<_> = p.storeys.iter().map(|s| s.walls.len()).collect();
        assert_eq!(walls, [11, 19, 7]);
        assert_eq!(ground.slab.matches('M').count(), 19);
        // Storeys are listed bottom to top, so their middles climb the view box (y down).
        let middles: Vec<_> = p.storeys.iter().map(|s| s.middle).collect();
        assert_eq!(middles, [76.9, 60.7, 16.8]);
        // The example's rooms are big enough for their names in any plan.
        assert!(
            p.storeys
                .iter()
                .flat_map(|s| &s.rooms)
                .all(|r| r.name_from == Some(0))
        );
    }

    /// A storey with one wide room and a long, narrow one (`name`), seen from `view`.
    fn narrow(view: &str, name: &str, width: f64) -> RoomView {
        let house = energybrain_house::parse(&format!(
            "view = \"{view}\"\n[[storey]]\nid = \"g\"\n\
             [[storey.room]]\nid = \"big\"\noutline = [[0, 0], [12, 0], [12, 8], [0, 8]]\n\
             [[storey.room]]\nid = \"n\"\nname = \"{name}\"\n\
             outline = [[12, 0], [{0}, 0], [{0}, 8], [12, 8]]",
            12.0 + width
        ))
        .unwrap();
        plan_view(&house, &fixtures::site()).storeys[0].rooms[1].clone()
    }

    #[test]
    fn names_show_only_where_they_fit() {
        assert_eq!(narrow("se", "Hall", 4.0).name_from, Some(0));
        assert_eq!(narrow("se", "Hall", 1.0).name_from, Some(400));
        assert_eq!(narrow("se", "Hall", 0.5).name_from, Some(900));
        assert_eq!(
            narrow("nw", "A rather long room name", 2.0).name_from,
            Some(1200)
        );
        assert_eq!(narrow("se", "A rather long room name", 1.0).name_from, None);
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
