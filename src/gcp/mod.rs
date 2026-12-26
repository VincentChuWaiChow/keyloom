//! Google Cloud.
use crate::{
    Limits, Result, Service,
    mapping::{rule, words},
};

#[cfg(feature = "bigtable")]
pub mod bigtable;
#[cfg(feature = "firestore")]
pub mod firestore;

/// Marks an entity as living in Firestore in Native mode.
pub enum FirestoreNative {}
impl Service for FirestoreNative {
    const ID: &'static str = "gcp/firestore";
    // The largest document depends on the edition, so the service checks the size.
    const LIMITS: Limits = Limits::TEXT;
    // https://docs.cloud.google.com/firestore/quotas
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(
            (1..=1500).contains(&name.len())
                && !name.contains('/')
                && !matches!(name, "." | "..")
                && !(name.len() >= 4 && name.starts_with("__") && name.ends_with("__")),
            "1 to 1500 bytes without /, and not . or .. or __x__",
        )
    }
}

/// Marks an entity as living in Bigtable.
pub enum CloudBigtable {}
impl Service for CloudBigtable {
    const ID: &'static str = "gcp/bigtable";
    // One cell: https://docs.cloud.google.com/bigtable/quotas#limits-data-size
    const LIMITS: Limits = Limits::TEXT.with_max_bytes(100 << 20);
    // https://docs.cloud.google.com/bigtable/docs/reference/admin/rpc/google.bigtable.admin.v2
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(
            (1..=50).contains(&name.len()) && words(name, b"_-.") && !name.starts_with(['-', '.']),
            "1 to 50 of a-z A-Z 0-9 _ - . and no leading - or .",
        )
    }
}
