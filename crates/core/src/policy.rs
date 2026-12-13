//! Policies propose setpoints; the arbiter combines the proposals per thermostat.
//!
//! A [`Thermostat`] is any device whose setpoint the policies decide. The policies:
//! - [`UserSetpointBase`]: the base is whatever the user set.
//! - [`PeakGuardCaps`]: caps for the thermostats the guard currently sheds (the shedding decision
//!   itself lives in [`crate::guard`], which owns the guard's state).
//! - [`ManualOverride`]: the user's value wins while an override is active.

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;

use crate::arbiter::SetpointRange;
use crate::device::Device;
use crate::floor::{Floor, Override};
use crate::guard::GuardState;
use crate::heat_pump::HeatPump;
use crate::ids::DeviceId;
use crate::units::{Celsius, CelsiusDelta};

/// Which policy produced a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyName {
    /// [`UserSetpointBase`].
    UserSetpointBase,
    /// [`PeakGuardCaps`].
    PeakGuard,
    /// [`ManualOverride`].
    ManualOverride,
}

impl PolicyName {
    /// Stable name for logs and the API.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserSetpointBase => "user_setpoint_base",
            Self::PeakGuard => "peak_guard",
            Self::ManualOverride => "manual_override",
        }
    }
}

/// Why a proposal was made.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Reason {
    /// The proposing policy.
    pub policy: PolicyName,
    /// Human-readable explanation.
    pub detail: String,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.policy.as_str(), self.detail)
    }
}

/// What a proposal asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProposalKind {
    /// What the floor wants absent other constraints. Required for any decision.
    Base(Celsius),
    /// A relative change (future: weather, tariff shifting).
    Adjust(CelsiusDelta),
    /// An upper limit (peak guard).
    Cap(Celsius),
    /// The human wins.
    Override(Celsius),
}

/// One policy's wish for one thermostat.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    /// Target thermostat.
    pub zone: DeviceId,
    /// What is proposed.
    pub kind: ProposalKind,
    /// Why.
    pub reason: Reason,
}

/// Read-only view policies decide from.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The current instant.
    pub now: Timestamp,
    /// All devices (policies only look at the thermostats).
    pub devices: &'a BTreeMap<DeviceId, Device>,
    /// The guard's current shed set.
    pub guard: &'a GuardState,
}

impl<'a> Context<'a> {
    /// The thermostats, in id order.
    pub fn thermostats(&self) -> impl Iterator<Item = Thermostat<'a>> {
        self.devices.values().filter_map(Thermostat::of)
    }
}

/// A device whose setpoint the policies decide.
#[derive(Debug, Clone, Copy)]
pub enum Thermostat<'a> {
    /// A floor.
    Floor(&'a Floor),
    /// A heat pump.
    HeatPump(&'a HeatPump),
}

impl<'a> Thermostat<'a> {
    /// The device's thermostat, if it has one.
    pub fn of(device: &'a Device) -> Option<Self> {
        match device {
            Device::Floor(f) => Some(Self::Floor(f)),
            Device::HeatPump(h) => Some(Self::HeatPump(h)),
            Device::Charger(_) | Device::Monitor(_) => None,
        }
    }

    /// The device id.
    pub fn id(self) -> &'a DeviceId {
        match self {
            Self::Floor(f) => f.id(),
            Self::HeatPump(h) => h.id(),
        }
    }

    /// The setpoint the user wants, if known.
    pub fn base(self) -> Option<Celsius> {
        match self {
            Self::Floor(f) => f.base,
            Self::HeatPump(h) => h.base.setpoint(),
        }
    }

    /// The setpoint while shed, if the base is known.
    pub fn shed_cap(self) -> Option<Celsius> {
        match self {
            Self::Floor(f) => f.shed_cap(),
            Self::HeatPump(h) => h.shed_cap(),
        }
    }

    /// The user's override in force at `now`, if any.
    pub fn active_override(self, now: Timestamp) -> Option<Override> {
        match self {
            Self::Floor(f) => f.active_override(now),
            Self::HeatPump(h) => h.active_override(now),
        }
    }

    /// The setpoints that may be written.
    pub fn range(self) -> SetpointRange {
        match self {
            Self::Floor(f) => SetpointRange {
                min: f.config.min_setpoint,
                max: f.config.max_setpoint,
            },
            Self::HeatPump(h) => SetpointRange {
                min: h.config.min_setpoint,
                max: h.config.max_setpoint,
            },
        }
    }
}

/// A source of proposals.
pub trait Policy {
    /// The policy's name.
    fn name(&self) -> PolicyName;
    /// Proposals for the current situation.
    fn propose(&self, ctx: &Context<'_>) -> Vec<Proposal>;
}

/// The user's own setpoint is the base.
#[derive(Debug, Clone, Copy, Default)]
pub struct UserSetpointBase;

impl Policy for UserSetpointBase {
    fn name(&self) -> PolicyName {
        PolicyName::UserSetpointBase
    }

    fn propose(&self, ctx: &Context<'_>) -> Vec<Proposal> {
        ctx.thermostats()
            .filter_map(|z| {
                let base = z.base()?;
                Some(Proposal {
                    zone: z.id().clone(),
                    kind: ProposalKind::Base(base),
                    reason: Reason {
                        policy: self.name(),
                        detail: format!("user setpoint {base}"),
                    },
                })
            })
            .collect()
    }
}

/// Caps for the thermostats the guard currently sheds.
#[derive(Debug, Clone, Copy, Default)]
pub struct PeakGuardCaps;

impl Policy for PeakGuardCaps {
    fn name(&self) -> PolicyName {
        PolicyName::PeakGuard
    }

    fn propose(&self, ctx: &Context<'_>) -> Vec<Proposal> {
        ctx.guard
            .shed
            .iter()
            .filter_map(|s| {
                let cap = Thermostat::of(ctx.devices.get(&s.device)?)?.shed_cap()?;
                Some(Proposal {
                    zone: s.device.clone(),
                    kind: ProposalKind::Cap(cap),
                    reason: Reason {
                        policy: self.name(),
                        detail: format!("shed to {cap}: {}", s.reason),
                    },
                })
            })
            .collect()
    }
}

/// The user's value wins while an override is active.
#[derive(Debug, Clone, Copy, Default)]
pub struct ManualOverride;

impl Policy for ManualOverride {
    fn name(&self) -> PolicyName {
        PolicyName::ManualOverride
    }

    fn propose(&self, ctx: &Context<'_>) -> Vec<Proposal> {
        ctx.thermostats()
            .filter_map(|z| {
                let o = z.active_override(ctx.now)?;
                Some(Proposal {
                    zone: z.id().clone(),
                    kind: ProposalKind::Override(o.value),
                    reason: Reason {
                        policy: self.name(),
                        detail: format!("user set {} while shed; kept until {}", o.value, o.until),
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor::tests::{config, ts};
    use crate::guard::Shed;
    use crate::units::Kw;

    fn zones() -> BTreeMap<DeviceId, Device> {
        let mut bathroom = Floor::new(config("bathroom", 1));
        bathroom.base = Some(Celsius::new(26.5));
        let mut hallway = Floor::new(config("hallway", 3));
        hallway.base = Some(Celsius::new(22.0));
        hallway.manual = Some(Override {
            value: Celsius::new(24.0),
            until: ts("2026-11-15T19:00:00Z"),
        });
        let basement = Floor::new(config("basement", 6));
        let mut all: BTreeMap<DeviceId, Device> = [bathroom, hallway, basement]
            .into_iter()
            .map(|z| (z.id().clone(), Device::Floor(z)))
            .collect();
        let car = crate::charger::ChargerConfig::default();
        all.insert(
            car.id.clone(),
            Device::Charger(crate::charger::Charger::new(car)),
        );
        all
    }

    fn shed(zone: &str) -> Shed {
        Shed {
            device: DeviceId::new(zone).unwrap(),
            since: ts("2026-11-15T17:00:00Z"),
            changed: ts("2026-11-15T17:00:00Z"),
            hold: crate::ladder::Hold::Setpoint { load: Kw::new(1.0) },
            reason: "projected 6 kWh > limit 4.7 kWh".to_owned(),
        }
    }

    #[test]
    fn names() {
        assert_eq!(UserSetpointBase.name().as_str(), "user_setpoint_base");
        assert_eq!(PeakGuardCaps.name().as_str(), "peak_guard");
        assert_eq!(ManualOverride.name().as_str(), "manual_override");
    }

    #[test]
    fn base_only_for_zones_with_a_known_setpoint() {
        let zones = zones();
        let guard = GuardState::default();
        let ctx = Context {
            now: ts("2026-11-15T17:00:00Z"),
            devices: &zones,
            guard: &guard,
        };
        let p = UserSetpointBase.propose(&ctx);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].kind, ProposalKind::Base(Celsius::new(26.5)));
        assert_eq!(
            p[0].reason.to_string(),
            "user_setpoint_base: user setpoint 26.5 °C"
        );
    }

    #[test]
    fn caps_for_shed_zones_with_a_base() {
        let zones = zones();
        let guard = GuardState {
            shed: vec![
                shed("bathroom"),
                shed("basement"),
                shed("gone"),
                shed("car"),
            ],
            ..GuardState::default()
        };
        let ctx = Context {
            now: ts("2026-11-15T17:00:00Z"),
            devices: &zones,
            guard: &guard,
        };
        let p = PeakGuardCaps.propose(&ctx);
        assert_eq!(
            p.len(),
            1,
            "basement has no base, 'gone' is unknown, 'car' is no thermostat"
        );
        assert_eq!(p[0].kind, ProposalKind::Cap(Celsius::new(22.5)));
        assert!(p[0].reason.detail.starts_with("shed to 22.5 °C: projected"));
    }

    #[test]
    fn override_only_while_active() {
        let zones = zones();
        let guard = GuardState::default();
        let mut ctx = Context {
            now: ts("2026-11-15T17:00:00Z"),
            devices: &zones,
            guard: &guard,
        };
        let p = ManualOverride.propose(&ctx);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].kind, ProposalKind::Override(Celsius::new(24.0)));
        assert!(
            p[0].reason
                .detail
                .contains("kept until 2026-11-15T19:00:00Z")
        );
        ctx.now = ts("2026-11-15T19:00:00Z");
        assert_eq!(ManualOverride.propose(&ctx), Vec::<Proposal>::new());
    }
}
