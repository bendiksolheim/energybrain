//! Pure domain for energybrain: units, clock, time, tariff, energy accounting, peaks, devices
//! (floors, EV chargers), policies, arbiter, actuator and engine.
//!
//! No async, no I/O, and no reading of the system clock: time always comes in as an argument.

// Tests compare exactly constructed floats on purpose.
#![cfg_attr(test, allow(clippy::float_cmp))]

pub mod actuator;
pub mod arbiter;
pub mod charger;
pub mod clock;
pub mod device;
pub mod energy;
pub mod engine;
pub mod floor;
pub mod guard;
pub mod heat_pump;
pub mod ids;
pub mod io;
pub mod ladder;
pub mod mode;
pub mod monitor;
pub mod peaks;
pub mod policy;
#[cfg(test)]
mod scenarios;
pub mod tariff;
pub mod time;
pub mod units;
