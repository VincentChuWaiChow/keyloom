//! DynamoDB adapter. Project only the attributes required by concrete access paths.
use crate::{Backend, Entity, Error, Key, Result, nonce};
use aws_sdk_dynamodb::{
    Client, operation::query::builders::QueryFluentBuilder, types::AttributeValue as Av,
};
use std::collections::HashMap;

pub type Attributes = Vec<(&'static str, String)>;
type Item = HashMap<String, Av>;
type Projection<T> = Box<dyn Fn(&T) -> Result<Attributes> + Send + Sync>;

pub struct Dynamo<T> {
    client: Client,
    table: String,
    project: Projection<T>,
}
fn key(k: &Key) -> Item {
    HashMap::from([
        ("pk".into(), Av::S(k.partition().into())),
        ("id".into(), Av::S(k.id().into())),
    ])
}
fn text<'a>(data: &'a Item, name: &str) -> Result<&'a str> {
    data.get(name)
        .and_then(|a| a.as_s().ok())
        .map(String::as_str)
        .ok_or(Error::Corrupt)
}
pub fn base_key(data: &Item) -> Result<Key> {
    Key::new(text(data, "pk")?, text(data, "id")?)
}

impl<T> Dynamo<T> {
    pub fn new(client: Client, table: impl Into<String>) -> Self {
        Self {
            client,
            table: table.into(),
            project: Box::new(|_| Ok(Vec::new())),
        }
    }
    pub fn with_projection(
        mut self,
        project: impl Fn(&T) -> Result<Attributes> + Send + Sync + 'static,
    ) -> Self {
        self.project = Box::new(project);
        self
    }
    /// Use the SDK query builder and paginator directly. GSIs are eventually consistent.
    pub fn query_index(&self, index: &str) -> QueryFluentBuilder {
        self.client
            .query()
            .table_name(&self.table)
            .index_name(index)
    }
}
impl<T: Entity> Backend<T> for Dynamo<T> {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        let r = self
            .client
            .get_item()
            .table_name(&self.table)
            .set_key(Some(key(k)))
            .consistent_read(true)
            .send()
            .await
            .map_err(Error::storage)?;
        let Some(data) = r.item else { return Ok(None) };
        Ok(Some((
            serde_json::from_str(text(&data, "payload")?)?,
            text(&data, "rev")?.to_owned(),
        )))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<()> {
        let mut item = key(k);
        item.insert("payload".into(), Av::S(serde_json::to_string(t)?));
        item.insert("rev".into(), Av::S(nonce()));
        for (name, value) in (self.project)(t)? {
            if name.is_empty()
                || value.is_empty()
                || item.insert(name.into(), Av::S(value)).is_some()
            {
                return Err(Error::InvalidKey);
            }
        }
        let put = self
            .client
            .put_item()
            .table_name(&self.table)
            .set_item(Some(item));
        let req = match expected {
            None => put
                .condition_expression("attribute_not_exists(#pk)")
                .expression_attribute_names("#pk", "pk"),
            Some(v) => put
                .condition_expression("#rev = :v")
                .expression_attribute_names("#rev", "rev")
                .expression_attribute_values(":v", Av::S(v.clone())),
        };
        req.send().await.map_err(|e| {
            if e.as_service_error()
                .is_some_and(|s| s.is_conditional_check_failed_exception())
            {
                Error::Conflict
            } else {
                Error::storage(e)
            }
        })?;
        Ok(())
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        self.client
            .delete_item()
            .table_name(&self.table)
            .set_key(Some(key(k)))
            .condition_expression("#rev = :v")
            .expression_attribute_names("#rev", "rev")
            .expression_attribute_values(":v", Av::S(v.clone()))
            .send()
            .await
            .map_err(|e| {
                if e.as_service_error()
                    .is_some_and(|s| s.is_conditional_check_failed_exception())
                {
                    Error::Conflict
                } else {
                    Error::storage(e)
                }
            })?;
        Ok(())
    }
}
