//! The `house` tool (PLAN.md §16): the house plan's storeys and rooms with their area, and
//! which device is in which room (from the configuration's `room`).

use energybrain_house::House;
use energybrain_view::history::Site;
use serde::Serialize;

/// The plan as the tool returns it.
#[derive(Debug, Serialize)]
pub struct Plan {
    /// Storeys, bottom to top.
    pub storeys: Vec<Storey>,
    /// Configured devices without a room on the plan.
    pub unplaced: Vec<String>,
}

/// One storey.
#[derive(Debug, Serialize)]
pub struct Storey {
    /// Id.
    pub id: String,
    /// Name.
    pub name: String,
    /// Rooms, in plan order.
    pub rooms: Vec<Room>,
}

/// One room.
#[derive(Debug, Serialize)]
pub struct Room {
    /// Id.
    pub id: String,
    /// Name.
    pub name: String,
    /// Floor area of the drawn outline, m², to 0.1.
    pub area_m2: f64,
    /// An outdoor area (driveway, terrace).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub outdoor: bool,
    /// The devices placed in it, by id.
    pub devices: Vec<String>,
}

/// `house` with the devices of `site` placed in it.
pub fn plan(site: &Site, house: &House) -> Plan {
    let in_room = |room: &str| -> Vec<String> {
        site.placements
            .iter()
            .filter(|p| p.room.as_str() == room)
            .map(|p| p.device.to_string())
            .collect()
    };
    let storeys: Vec<Storey> = house
        .storeys()
        .iter()
        .map(|s| Storey {
            id: s.id.to_string(),
            name: s.name.clone(),
            rooms: s
                .rooms
                .iter()
                .map(|r| Room {
                    id: r.id.to_string(),
                    name: r.name.clone(),
                    area_m2: (r.outline.area().value() * 10.0).round() / 10.0,
                    outdoor: r.outdoor,
                    devices: in_room(r.id.as_str()),
                })
                .collect(),
        })
        .collect();
    let placed = |id: &str| {
        storeys
            .iter()
            .flat_map(|s| &s.rooms)
            .any(|r| r.devices.iter().any(|d| d == id))
    };
    let unplaced = site
        .devices
        .iter()
        .map(|d| d.id.to_string())
        .filter(|id| !placed(id))
        .collect();
    Plan { storeys, unplaced }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_view::history::fixtures::site;

    use super::*;

    pub(crate) fn example() -> House {
        energybrain_house::parse(include_str!("../../../config/house.example.toml")).unwrap()
    }

    #[test]
    fn rooms_carry_their_area_and_devices() {
        let mut site = site();
        // In a room the plan doesn't have: unplaced.
        site.placements[3].room = energybrain_house::RoomId::new("sauna").unwrap();
        insta::assert_json_snapshot!(plan(&site, &example()));
    }
}
