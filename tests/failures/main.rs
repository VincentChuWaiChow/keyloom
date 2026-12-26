//! KL-06. What a caller sees when stored data, the network or the provider misbehaves.
//!
//! Each adapter talks to a scripted loopback server, so no database is needed. The ignored
//! tests lose responses in front of a real local engine, and delete a Cosmos container.
#[path = "../../examples/tournament/model.rs"]
#[allow(dead_code)]
mod model;
#[allow(dead_code)]
mod net;

mod memory;

// The scripted account and the emulator both need key authentication.
#[cfg(feature = "cosmos-emulator")]
mod cosmos;
#[cfg(feature = "dynamodb")]
mod dynamodb;
// The scripted server needs `gcloud-sdk`, which `bigtable` alone does not enable.
#[cfg(any(feature = "firestore", feature = "bigtable-emulator"))]
mod gcp;
#[cfg(feature = "mongo")]
mod mongo;
#[cfg(feature = "oracle-nosql")]
mod oracle;

/// Serde can derive this type, but JSON object keys must be strings.
#[derive(serde::Serialize, serde::Deserialize)]
struct Unencodable(std::collections::HashMap<(u8, u8), u8>);
impl Unencodable {
    fn new() -> Self {
        Self([((1, 2), 3)].into())
    }
}
impl keyloom::Entity for Unencodable {
    fn key(&self) -> keyloom::Result<keyloom::Key> {
        model::sample().key()
    }
}
