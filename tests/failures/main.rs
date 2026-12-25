//! KL-06. What a caller sees when stored data, the network or the provider misbehaves.
//!
//! Each adapter talks to a scripted loopback server, so no database is needed. The ignored
//! tests repeat the lost-response cases through a proxy in front of a real local engine.
#[path = "../../examples/tournament/model.rs"]
#[allow(dead_code)]
mod model;
#[allow(dead_code)]
mod net;

// The scripted account and the emulator both need key authentication.
#[cfg(feature = "cosmos-emulator")]
mod cosmos;
#[cfg(feature = "dynamodb")]
mod dynamodb;
