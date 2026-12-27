//! Oracle.
use crate::{
    Limits, Result, Service,
    mapping::{rule, words},
};

#[cfg(feature = "oracle-nosql")]
pub mod nosql;

/// Marks an entity as living in Oracle NoSQL Database.
pub enum NosqlDatabase {}
impl Service for NosqlDatabase {
    const ID: &'static str = "oracle/nosql";
    // The cloud service limits the primary key. The size of a row depends on the server.
    // https://docs.oracle.com/en/cloud/paas/nosql-cloud/dtddt/oracle-nosql-database-cloud-service-limits.html
    const LIMITS: Limits = Limits::TEXT.with_max_key_bytes(64);
    // https://docs.oracle.com/en/database/other-databases/nosql-database/25.1/sqlreferencefornosql/constraints.html
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(
            name.len() <= 256
                && words(name, b"_")
                && name.starts_with(|c: char| c.is_ascii_alphabetic()),
            "a letter, then up to 255 letters, digits or _",
        )
    }
}
