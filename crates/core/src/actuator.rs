//! Turns a read-back heater's decision into a write only when needed.
//!
//! A write happens when the target differs from the heater's current setpoint by more than
//! the deadband, and not more often than `min_interval` per heater — except restores, which
//! are never delayed (the guard's stagger already paces them). Nothing is written in
//! `Observe` (a "would write" is reported instead) or `Off`. A write-only heater's repeats
//! and resends are [`crate::heater::Heater::actuate`]'s.

use jiff::Timestamp;

use crate::heater::ReadBack;
use crate::mode::Mode;
use crate::units::{Celsius, CelsiusDelta};

/// What to send to one heater.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Actuation {
    /// Nothing.
    None,
    /// Write this setpoint (active mode).
    Write(Celsius),
    /// A write-only heater's last command again: its repeat, or a resend while shed.
    Repeat(Celsius),
    /// Would write this setpoint (observe mode).
    WouldWrite(Celsius),
}

/// Decides whether to write `target` to the heater behind `link` at `now`, with its
/// `deadband` and minimum interval. `would` is our last would-write in observe mode.
/// `restore` marks a write back towards the base, which is never rate-limited.
pub fn actuate(
    mode: Mode,
    link: &ReadBack,
    deadband: CelsiusDelta,
    would: Option<(Celsius, Timestamp)>,
    target: Celsius,
    now: Timestamp,
    restore: bool,
) -> Actuation {
    let min_interval = link.settings.min_interval;
    // In observe mode nothing reaches the heater, so our own would-writes stand in for its
    // state. Otherwise trust what it reports, except right after a write it has not echoed
    // yet: the report predates the write. Without an echo within `min_interval` the write is
    // presumed lost and the report wins again (so it is retried).
    let (current, last) = match mode {
        Mode::Observe => (would.map(|(v, _)| v).or(link.reported), would),
        Mode::Active | Mode::Off => {
            let unconfirmed = link
                .last_write
                .filter(|&(_, at)| link.awaiting_echo && now.duration_since(at) < min_interval)
                .map(|(v, _)| v);
            (
                unconfirmed
                    .or(link.reported)
                    .or(link.last_write.map(|(v, _)| v)),
                link.last_write,
            )
        }
    };
    let close = |a: Celsius, b: Celsius| (a - b).abs() <= deadband;
    if current.is_some_and(|c| close(c, target)) {
        return Actuation::None;
    }
    if let Some((value, at)) = last {
        let recent = now.duration_since(at) < min_interval;
        // Already sent and not yet echoed, or rate-limited.
        if recent && (close(value, target) || !restore) {
            return Actuation::None;
        }
    }
    match mode {
        Mode::Active => Actuation::Write(target),
        Mode::Observe => Actuation::WouldWrite(target),
        Mode::Off => Actuation::None,
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;
    use crate::heater::ReadBackSettings;
    use crate::heater::tests::ts;

    fn c(v: f64) -> Celsius {
        Celsius::new(v)
    }

    /// A heater's link, and our last would-write.
    struct Zone {
        link: ReadBack,
        last_would_write: Option<(Celsius, Timestamp)>,
    }

    fn zone(reported: Option<f64>) -> Zone {
        Zone {
            link: ReadBack {
                settings: ReadBackSettings::default(),
                reported: reported.map(c),
                last_write: None,
                awaiting_echo: false,
            },
            last_would_write: None,
        }
    }

    fn actuate(mode: Mode, z: &Zone, target: Celsius, now: Timestamp, restore: bool) -> Actuation {
        super::actuate(
            mode,
            &z.link,
            CelsiusDelta::new(0.25),
            z.last_would_write,
            target,
            now,
            restore,
        )
    }

    const T0: &str = "2026-11-15T17:00:00Z";

    #[test]
    fn writes_only_outside_the_deadband() {
        let z = zone(Some(22.0));
        let now = ts(T0);
        assert_eq!(
            actuate(Mode::Active, &z, c(22.2), now, false),
            Actuation::None
        );
        assert_eq!(
            actuate(Mode::Active, &z, c(18.0), now, false),
            Actuation::Write(c(18.0))
        );
        // With nothing reported, write.
        assert_eq!(
            actuate(Mode::Active, &zone(None), c(18.0), now, false),
            Actuation::Write(c(18.0))
        );
    }

    #[test]
    fn never_writes_in_observe_or_off() {
        let z = zone(Some(22.0));
        let now = ts(T0);
        assert_eq!(
            actuate(Mode::Observe, &z, c(18.0), now, false),
            Actuation::WouldWrite(c(18.0))
        );
        assert_eq!(actuate(Mode::Off, &z, c(18.0), now, true), Actuation::None);
    }

    #[test]
    fn rate_limit_applies_to_sheds_but_not_restores() {
        let mut z = zone(Some(18.0));
        z.link.last_write = Some((c(18.0), ts(T0)));
        let soon = ts(T0) + SignedDuration::from_secs(30);
        assert_eq!(
            actuate(Mode::Active, &z, c(16.0), soon, false),
            Actuation::None
        );
        assert_eq!(
            actuate(Mode::Active, &z, c(22.0), soon, true),
            Actuation::Write(c(22.0))
        );
        let later = ts(T0) + SignedDuration::from_secs(60);
        assert_eq!(
            actuate(Mode::Active, &z, c(16.0), later, false),
            Actuation::Write(c(16.0))
        );
    }

    #[test]
    fn does_not_resend_while_waiting_for_the_echo() {
        let mut z = zone(Some(22.0));
        z.link.last_write = Some((c(18.0), ts(T0)));
        let soon = ts(T0) + SignedDuration::from_secs(10);
        assert_eq!(
            actuate(Mode::Active, &z, c(18.0), soon, true),
            Actuation::None
        );
        // No echo after a minute: try again.
        let later = ts(T0) + SignedDuration::from_secs(61);
        assert_eq!(
            actuate(Mode::Active, &z, c(18.0), later, true),
            Actuation::Write(c(18.0))
        );
    }

    /// Restoring right after a shed write, before the thermostat echoed it: its last report
    /// still shows the base, but the shed value is what it will end up with.
    #[test]
    fn an_unconfirmed_write_counts_as_the_current_setpoint() {
        let mut z = zone(Some(26.5));
        z.link.last_write = Some((c(22.5), ts(T0)));
        z.link.awaiting_echo = true;
        let soon = ts(T0) + SignedDuration::from_secs(1);
        assert_eq!(
            actuate(Mode::Active, &z, c(26.5), soon, true),
            Actuation::Write(c(26.5))
        );
        // No echo within a minute: the write is presumed lost and the report wins.
        let later = ts(T0) + SignedDuration::from_secs(60);
        assert_eq!(
            actuate(Mode::Active, &z, c(26.5), later, true),
            Actuation::None
        );
    }

    #[test]
    fn observe_mode_tracks_its_own_would_writes() {
        let mut z = zone(Some(22.0));
        let now = ts(T0);
        z.last_would_write = Some((c(18.0), now));
        // The simulated thermostat is already at 18: nothing more to report.
        assert_eq!(
            actuate(Mode::Observe, &z, c(18.0), now, false),
            Actuation::None
        );
        // Restoring is reported straight away.
        assert_eq!(
            actuate(Mode::Observe, &z, c(22.0), now, true),
            Actuation::WouldWrite(c(22.0))
        );
    }
}
