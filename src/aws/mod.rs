//! Amazon Web Services.
use crate::{
    Limits, Result, Service,
    mapping::{rule, words},
};

#[cfg(feature = "dynamodb")]
pub mod dynamodb;

/// Marks an entity as living in Amazon DynamoDB. Its payload is one string with JSON.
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

/// The same database, but the payload is a map with one typed attribute for each field, as PHP's
/// `Marshaler` writes it. The AWS console and other tools can then read the fields.
///
/// Both markers read both forms, so an entity can change its declaration while the table is in use.
/// First update every program that uses the table to a version of Keyloom that reads both forms.
pub enum DynamoDbTyped {}
impl Service for DynamoDbTyped {
    const ID: &'static str = "aws/dynamodb-typed";
    const LIMITS: Limits = Limits::DYNAMODB_TYPED;
    fn check_table(name: &str) -> Result<(), &'static str> {
        DynamoDb::check_table(name)
    }
}
