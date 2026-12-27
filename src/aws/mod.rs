//! Amazon Web Services.
use crate::{
    Limits, Result, Service,
    mapping::{rule, words},
};

#[cfg(feature = "dynamodb")]
pub mod dynamodb;

/// Marks an entity as living in Amazon DynamoDB.
pub enum DynamoDb {}
impl Service for DynamoDb {
    const ID: &'static str = "aws/dynamodb";
    const LIMITS: Limits = Limits::DYNAMODB;
    // https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/HowItWorks.NamingRulesDataTypes.html
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(
            (3..=255).contains(&name.len()) && words(name, b"_-."),
            "3 to 255 of a-z A-Z 0-9 _ - .",
        )
    }
}
