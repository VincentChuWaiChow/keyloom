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
            (1..=255).contains(&name.chars().count())
                && !name.contains(['/', '\\', '?', '#'])
                // The SDK puts the name into a URL, which drops a tab or a line break. The name
                // would then reach another container. `.` and `..` are steps in a path.
                && !name.contains(char::is_control)
                && !matches!(name, "." | "..")
                && !name.ends_with(' '),
            "1 to 255 characters without / \\ ? # or control characters, not . or .., \
             and no space at the end",
        )
    }
}
