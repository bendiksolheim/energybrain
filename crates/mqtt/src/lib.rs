//! MQTT adapter: a pure translation layer ([`translate`], with mapped properties read and
//! written in `mapping` and the Tasmota IR driver's JSON in `tasmota`) and a thin rumqttc
//! transport ([`transport`]).

mod mapping;
mod tasmota;
pub mod translate;
pub mod transport;

pub use translate::{Decoded, Publish, Translator};
pub use transport::{Link, PublishError, Publisher, TransportEvent, connect};
