//! Floors (the `floor` kind): a heating thermostat whose setpoint we can read and write,
//! optionally with power and energy readings. Configuration plus what we have learned.

use jiff::{SignedDuration, Timestamp};

use crate::guard::{GuardEvent, ReleaseReason};
use crate::ids::DeviceId;
use crate::ladder::{Down, Hold, Moment, Shed, Step, Up};
use crate::time::HourStart;
use crate::units::{Celsius, CelsiusDelta, Kw, Kwh};

/// Static configuration of one floor.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorConfig {
    /// Identifier, used in topics and storage.
    pub id: DeviceId,
    /// Human-readable name.
    pub name: String,
    /// Shed order: **lower numbers shed first** and are restored last.
    pub priority: u8,
    /// How far below its base the zone is set while shed.
    pub shed_delta: CelsiusDelta,
    /// Lowest setpoint ever written.
    pub min_setpoint: Celsius,
    /// Highest setpoint ever written.
    pub max_setpoint: Celsius,
    /// Whether the guard may shed this zone (default; HomeKit can override at runtime).
    pub shed_allowed: bool,
    /// Load estimate before anything has been measured or learned.
    pub nominal_kw: Kw,
    /// Tuning.
    pub settings: FloorSettings,
}

/// A floor's tuning (each floor has its own; the defaults suit a Heatit Z-TRM3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloorSettings {
    /// A report within this distance of our last write is an echo of it.
    pub echo_tolerance: CelsiusDelta,
    /// How long a manual override keeps a zone out of shedding.
    pub override_duration: SignedDuration,
    /// Power above this counts as "heating".
    pub heating_threshold: Kw,
    /// Weight of a new power report in the learned heating power (0–1).
    pub learn_rate: f64,
    /// Stays shed at least this long (unless it stops being sheddable).
    pub min_shed_duration: SignedDuration,
    /// How long a fresh shed is credited before the meter is trusted to show it.
    pub settle: SignedDuration,
    /// Setpoint differences up to this are not worth a write.
    pub deadband: CelsiusDelta,
    /// Minimum time between non-restore writes.
    pub min_interval: SignedDuration,
}

impl Default for FloorSettings {
    fn default() -> Self {
        Self {
            echo_tolerance: CelsiusDelta::new(0.25),
            override_duration: SignedDuration::from_hours(2),
            heating_threshold: Kw::new(0.05),
            learn_rate: 0.2,
            min_shed_duration: SignedDuration::from_mins(5),
            settle: SignedDuration::from_secs(90),
            deadband: CelsiusDelta::new(0.25),
            min_interval: SignedDuration::from_secs(60),
        }
    }
}

/// A user override: the zone is kept at `value` and not shed until `until`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Override {
    /// The user's setpoint.
    pub value: Celsius,
    /// When the override ends.
    pub until: Timestamp,
}

/// How a reported setpoint was interpreted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetpointReport {
    /// It matches our last write.
    Echo,
    /// The user changed the setpoint; it is the new base.
    NewBase(Celsius),
    /// The user raised the setpoint above the shed cap: new base and an override.
    Override(Override),
}

/// A floor and everything known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct Floor {
    /// Static configuration.
    pub config: FloorConfig,
    /// The setpoint the user wants (learned from non-echo reports; persisted).
    pub base: Option<Celsius>,
    /// The thermostat's last reported setpoint.
    pub reported: Option<Celsius>,
    /// Our last real write (persisted).
    pub last_write: Option<(Celsius, Timestamp)>,
    /// No setpoint report has arrived since `last_write` (not persisted).
    pub awaiting_echo: bool,
    /// Our last "would write" in observe mode, standing in for the thermostat's state.
    pub last_would_write: Option<(Celsius, Timestamp)>,
    /// Last power report.
    pub power: Option<(Kw, Timestamp)>,
    /// Learned power while heating (persisted).
    pub heating_kw: Option<Kw>,
    /// Runtime shed permission from HomeKit (persisted); wins over the config default.
    pub shed_allowed_override: Option<bool>,
    /// Active or expired manual override (persisted).
    pub manual: Option<Override>,
    /// The thermostat's kWh counter at the first report of an hour.
    energy_mark: Option<(HourStart, Kwh)>,
}

impl Floor {
    /// A floor with nothing learned yet.
    pub fn new(config: FloorConfig) -> Self {
        Self {
            config,
            base: None,
            reported: None,
            last_write: None,
            awaiting_echo: false,
            last_would_write: None,
            power: None,
            heating_kw: None,
            shed_allowed_override: None,
            manual: None,
            energy_mark: None,
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        &self.config.id
    }

    /// Whether shedding is currently permitted for this zone.
    pub fn shed_allowed(&self) -> bool {
        self.shed_allowed_override
            .unwrap_or(self.config.shed_allowed)
    }

    /// The override in force at `now`, if any.
    pub fn active_override(&self, now: Timestamp) -> Option<Override> {
        self.manual.filter(|o| o.until > now)
    }

    /// Whether the guard may shed this zone at `now`: permitted, base known, no override.
    pub fn sheddable(&self, now: Timestamp) -> bool {
        self.shed_allowed() && self.base.is_some() && self.active_override(now).is_none()
    }

    /// The setpoint while shed, if the base is known.
    pub fn shed_cap(&self) -> Option<Celsius> {
        self.base
            .map(|b| (b - self.config.shed_delta).max(self.config.min_setpoint))
    }

    /// Best current estimate of the zone's load: last power report, else learned heating
    /// power, else the configured nominal power.
    pub fn load(&self) -> Kw {
        self.power
            .map(|(p, _)| p)
            .or(self.heating_kw)
            .unwrap_or(self.config.nominal_kw)
    }

    /// Whether the last power report shows the zone heating.
    pub fn is_drawing(&self) -> bool {
        self.power
            .is_some_and(|(p, _)| p > self.config.settings.heating_threshold)
    }

    /// Interprets a setpoint report. `cap` is the shed cap if the zone is currently shed.
    pub fn on_setpoint(
        &mut self,
        at: Timestamp,
        value: Celsius,
        cap: Option<Celsius>,
    ) -> SetpointReport {
        let settings = self.config.settings;
        self.reported = Some(value);
        self.awaiting_echo = false;
        let tol = settings.echo_tolerance;
        if self
            .last_write
            .is_some_and(|(w, _)| (value - w).abs() <= tol)
        {
            return SetpointReport::Echo;
        }
        self.base = Some(value);
        self.last_would_write = None;
        match cap {
            Some(c) if value > c + tol => {
                let o = Override {
                    value,
                    until: at + settings.override_duration,
                };
                self.manual = Some(o);
                SetpointReport::Override(o)
            }
            _ => SetpointReport::NewBase(value),
        }
    }

    /// Records a power report. Returns the updated learned heating power if it changed.
    pub fn on_power(&mut self, at: Timestamp, power: Kw) -> Option<Kw> {
        let settings = self.config.settings;
        self.power = Some((power, at));
        if power <= settings.heating_threshold {
            return None;
        }
        let learned = self.heating_kw.map_or(power, |old| {
            old * (1.0 - settings.learn_rate) + power * settings.learn_rate
        });
        self.heating_kw = Some(learned);
        Some(learned)
    }

    /// Records the thermostat's kWh counter. When the first report of a new hour arrives
    /// right after the previous hour, returns that previous hour's energy.
    pub fn on_energy(&mut self, at: Timestamp, total: Kwh) -> Option<(HourStart, Kwh)> {
        let hour = HourStart::containing(at);
        match self.energy_mark {
            Some((mark, _)) if hour <= mark => None,
            Some((mark, mark_total)) => {
                self.energy_mark = Some((hour, total));
                (hour == mark.next() && total >= mark_total).then(|| (mark, total - mark_total))
            }
            None => {
                self.energy_mark = Some((hour, total));
                None
            }
        }
    }
}

/// The floor's ladder (PLAN.md §11): one rung, its shed cap. See [`crate::ladder`].
impl Floor {
    /// A shed floor must be let go once it may no longer be shed (switched off in HomeKit,
    /// overridden by the user).
    pub(crate) fn drop_reason(&self, now: Timestamp) -> Option<ReleaseReason> {
        (!self.sheddable(now)).then_some(ReleaseReason::NotSheddable)
    }

    /// A floor still drawing (always in observe mode, where nothing is written) is credited
    /// its whole saving since the shed; one that switched off only for `settle`, while the
    /// meter's moving average catches up.
    pub(crate) fn credit(&self, shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if self.is_drawing() {
            load * at.from(shed.since)
        } else if at.now.duration_since(shed.since) < self.config.settings.settle {
            load.for_one_hour() * at.remaining()
        } else {
            Kwh::ZERO
        }
    }

    /// A floor released while still drawing saved what the meter never saw.
    pub(crate) fn unseen(&self, shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if self.is_drawing() {
            load * at.since(shed.since)
        } else {
            Kwh::ZERO
        }
    }

    /// Only a floor that may be shed and is drawing now offers anything: shedding an idle
    /// floor saves nothing.
    pub(crate) fn down(&self, held: bool, at: &Moment, excess: Kwh) -> Down {
        if held || !self.sheddable(at.now) || !self.is_drawing() {
            return Down::NOTHING;
        }
        let load = self.load();
        let step = (excess > Kwh::ZERO).then(|| Step {
            hold: Hold::Floor { load },
            event: GuardEvent::Shed {
                device: self.id().clone(),
                load,
                projected: at.projected,
                limit: at.limit,
            },
        });
        Down {
            cover: load.for_one_hour() * at.remaining(),
            step,
        }
    }

    /// Back once it has been shed for `min_shed_duration` and its load fits in `room`.
    pub(crate) fn up(&self, shed: &Shed, load: Kw, at: &Moment, room: Kwh) -> Up {
        let comeback = load.for_one_hour() * at.remaining();
        if at.now.duration_since(shed.since) >= self.config.settings.min_shed_duration
            && comeback < room
        {
            Up::Release
        } else {
            Up::Wait
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    pub(crate) fn config(id: &str, priority: u8) -> FloorConfig {
        FloorConfig {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority,
            shed_delta: CelsiusDelta::new(4.0),
            min_setpoint: Celsius::new(5.0),
            max_setpoint: Celsius::new(35.0),
            shed_allowed: true,
            nominal_kw: Kw::new(1.0),
            settings: FloorSettings::default(),
        }
    }

    fn c(v: f64) -> Celsius {
        Celsius::new(v)
    }

    #[test]
    fn first_report_is_the_base() {
        let mut z = Floor::new(config("bathroom", 1));
        assert_eq!(z.id().as_str(), "bathroom");
        let t = ts("2026-11-15T17:00:00Z");
        assert_eq!(
            z.on_setpoint(t, c(26.5), None),
            SetpointReport::NewBase(c(26.5))
        );
        assert_eq!(z.base, Some(c(26.5)));
        assert_eq!(z.reported, Some(c(26.5)));
        assert_eq!(z.shed_cap(), Some(c(22.5)));
    }

    #[test]
    fn echoes_never_change_the_base_however_late() {
        let mut z = Floor::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        z.last_write = Some((c(22.5), ts("2026-11-15T17:00:00Z")));
        z.awaiting_echo = true;
        // Hours later (e.g. after a restart) the shed value is still an echo.
        let late = ts("2026-11-15T23:00:00Z");
        assert_eq!(z.on_setpoint(late, c(22.6), None), SetpointReport::Echo);
        assert!(!z.awaiting_echo);
        assert_eq!(z.base, Some(c(26.5)));
        assert_eq!(z.reported, Some(c(22.6)));
    }

    #[test]
    fn raising_above_the_cap_while_shed_is_an_override() {
        let mut z = Floor::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        z.last_write = Some((c(22.5), ts("2026-11-15T17:00:00Z")));
        z.last_would_write = Some((c(22.5), ts("2026-11-15T17:00:00Z")));
        let t = ts("2026-11-15T17:10:00Z");
        let o = Override {
            value: c(27.0),
            until: ts("2026-11-15T19:10:00Z"),
        };
        assert_eq!(
            z.on_setpoint(t, c(27.0), Some(c(22.5))),
            SetpointReport::Override(o)
        );
        assert_eq!(z.base, Some(c(27.0)));
        assert_eq!(z.last_would_write, None);
        assert_eq!(z.active_override(t), Some(o));
        assert!(!z.sheddable(t));
        // Once expired the zone is sheddable again and keeps the value as base.
        assert_eq!(z.active_override(o.until), None);
        assert!(z.sheddable(o.until));
        assert_eq!(z.base, Some(c(27.0)));
    }

    #[test]
    fn lowering_while_shed_just_moves_the_base() {
        let mut z = Floor::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        z.last_write = Some((c(22.5), ts("2026-11-15T17:00:00Z")));
        let r = z.on_setpoint(ts("2026-11-15T17:10:00Z"), c(21.0), Some(c(22.5)));
        assert_eq!(r, SetpointReport::NewBase(c(21.0)));
        assert_eq!(z.manual, None);
        assert_eq!(z.shed_cap(), Some(c(17.0)));
    }

    #[test]
    fn cap_is_clamped_to_min_setpoint() {
        let mut z = Floor::new(config("basement", 6));
        z.base = Some(c(7.0));
        assert_eq!(z.shed_cap(), Some(c(5.0)));
        z.base = None;
        assert_eq!(z.shed_cap(), None);
    }

    #[test]
    fn shed_permission() {
        let t = ts("2026-11-15T17:00:00Z");
        let mut z = Floor::new(config("guest_1", 4));
        assert!(!z.sheddable(t), "no base yet");
        z.base = Some(c(18.0));
        assert!(z.sheddable(t));
        z.shed_allowed_override = Some(false);
        assert!(!z.shed_allowed());
        assert!(!z.sheddable(t));
        z.config.shed_allowed = false;
        z.shed_allowed_override = Some(true);
        assert!(z.sheddable(t), "runtime switch wins over config");
    }

    #[test]
    fn load_estimate_prefers_measurement_then_learning_then_nominal() {
        let mut z = Floor::new(config("bathroom", 1));
        assert_eq!(z.load(), Kw::new(1.0));
        z.heating_kw = Some(Kw::new(1.8));
        assert_eq!(z.load(), Kw::new(1.8));
        assert!(!z.is_drawing());
        z.on_power(ts("2026-11-15T17:00:00Z"), Kw::new(0.01));
        assert_eq!(z.load(), Kw::new(0.01), "idle zone contributes nothing");
        assert!(!z.is_drawing());
    }

    #[test]
    fn learns_heating_power_while_heating() {
        let mut z = Floor::new(config("laundry", 2));
        let t = ts("2026-11-15T17:00:00Z");
        assert_eq!(
            z.on_power(t, Kw::new(0.03)),
            None,
            "idle reports teach nothing"
        );
        assert_eq!(z.heating_kw, None);
        assert_eq!(z.on_power(t, Kw::new(0.5)), Some(Kw::new(0.5)));
        let learned = z.on_power(t, Kw::new(1.0)).unwrap();
        assert!((learned.value() - 0.6).abs() < 1e-12);
        assert!(z.is_drawing());
    }

    #[test]
    fn hourly_energy_from_the_thermostat_counter() {
        let mut z = Floor::new(config("bathroom", 1));
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:00:30Z"), Kwh::new(100.0)),
            None
        );
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:30:00Z"), Kwh::new(100.6)),
            None
        );
        assert_eq!(
            z.on_energy(ts("2026-11-15T18:01:00Z"), Kwh::new(101.2)),
            Some((
                HourStart::containing(ts("2026-11-15T17:00:00Z")),
                Kwh::new(101.2) - Kwh::new(100.0)
            ))
        );
        // A report from an earlier hour is ignored.
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:59:00Z"), Kwh::new(101.0)),
            None
        );
        // A gap of an hour or more, or a counter reset, gives nothing.
        assert_eq!(
            z.on_energy(ts("2026-11-15T20:00:00Z"), Kwh::new(103.0)),
            None
        );
        assert_eq!(z.on_energy(ts("2026-11-15T21:00:00Z"), Kwh::new(1.0)), None);
    }

    #[test]
    fn default_settings() {
        let s = FloorSettings::default();
        assert_eq!(s.min_shed_duration, SignedDuration::from_mins(5));
        assert_eq!(s.settle, SignedDuration::from_secs(90));
        assert_eq!(s.deadband, CelsiusDelta::new(0.25));
        assert_eq!(s.min_interval, SignedDuration::from_secs(60));
        assert_eq!(s.echo_tolerance, CelsiusDelta::new(0.25));
        assert_eq!(s.override_duration, SignedDuration::from_hours(2));
        assert_eq!(s.heating_threshold, Kw::new(0.05));
        assert_eq!(s.learn_rate, 0.2);
    }
}
