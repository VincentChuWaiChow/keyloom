//! Microsoft Azure.
use crate::{Limits, Result, Service, mapping::rule};

#[cfg(feature = "cosmos")]
pub mod cosmos;

/// Marks an entity as living in Azure Cosmos DB for NoSQL.
pub enum CosmosNoSql {}
impl Service for CosmosNoSql {
    const ID: &'static str = "azure/cosmos-nosql";
    const LIMITS: Limits = Limits::COSMOS;
    // https://learn.microsoft.com/en-us/azure/cosmos-db/concepts-limits
    // https://learn.microsoft.com/en-us/dotnet/api/microsoft.azure.cosmos.databaseproperties.id
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(
            (1..=255).contains(&name.chars().count()) && !name.contains(['/', '\\', '?', '#']),
            "1 to 255 characters without / \\ ? #",
        )
    }
}
