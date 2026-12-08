//! Pure presentation for the web app: no I/O, no clock, no async. Compiles to native (server)
//! and `wasm32-unknown-unknown` (browser), so the browser and the server share these types
//! and functions, and they are tested here under the coverage gate (PLAN.md §10).

pub mod chart;
pub mod dashboard;
pub mod day;
pub mod device;
pub mod events;
pub mod fmt;
pub mod history;
pub mod house;
pub mod month;
pub mod shed;
pub mod stack;
pub mod status;
