//! DynamoDB adapter. Project only the attributes required by concrete access paths.
use crate::{
    Backend, Connect, Entity, Error, Key, Limits, Mapped, Result, Service,
    aws::{DynamoDb, DynamoDbTyped},
    marshal::{JsonText, Marshaler, from_typed},
    nonce,
};
use aws_sdk_dynamodb::{
    Client,
    config::{
        ConfigBag, Intercept, RuntimeComponents,
        interceptors::{
            BeforeDeserializationInterceptorContextRef, BeforeTransmitInterceptorContextRef,
        },
    },
    error::{BoxError, SdkError},
    operation::{
        delete_item::DeleteItemError, put_item::PutItemError, query::builders::QueryFluentBuilder,
    },
    types::AttributeValue as Av,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub use crate::mapping::Attributes;
type Item = HashMap<String, Av>;
const LIMITS: Limits = DynamoDb::LIMITS;
const TYPED: Limits = DynamoDbTyped::LIMITS;
type Projection<T> = Box<dyn Fn(&T) -> Result<Attributes> + Send + Sync>;

pub struct Dynamo<T> {
    client: Client,
    table: String,
    project: Projection<T>,
    typed: bool,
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
/// DynamoDB counts the UTF-8 bytes of every attribute name and string value.
/// <https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/CapacityUnitCalculations.html>
fn size(item: &Item) -> usize {
    let value = |a: &Av| a.as_s().map_or(0, String::len);
    item.iter().map(|(name, a)| name.len() + value(a)).sum()
}
fn to_attribute(v: Value) -> Av {
    match v {
        Value::Null => Av::Null(true),
        Value::Bool(b) => Av::Bool(b),
        Value::Number(n) => Av::N(n.to_string()),
        Value::String(s) => Av::S(s),
        Value::Array(a) => Av::L(a.into_iter().map(to_attribute).collect()),
        Value::Object(o) => {
            let entries = o.into_iter().map(|(name, v)| (name, to_attribute(v)));
            Av::M(entries.collect())
        }
    }
}
/// Keyloom writes no sets and no bytes. A `replace` would turn them into lists, so they are not read.
fn from_attribute(a: Av) -> Result<Value> {
    Ok(match a {
        Av::Null(_) => Value::Null,
        Av::Bool(b) => Value::Bool(b),
        Av::N(n) => Value::Number(n.parse().map_err(|_| Error::Corrupt)?),
        Av::S(s) => Value::String(s),
        Av::L(a) => a.into_iter().map(from_attribute).collect::<Result<_>>()?,
        Av::M(o) => {
            let entries = o
                .into_iter()
                .map(|(name, a)| Ok((name, from_attribute(a)?)));
            Value::Object(entries.collect::<Result<_>>()?)
        }
        _ => return Err(Error::Corrupt),
    })
}
pub fn base_key(data: &Item) -> Result<Key> {
    Key::new(text(data, "pk")?, text(data, "id")?)
}

/// Attempts that were not rejected with HTTP 4xx. The SDK can resend such a request, and its
/// condition then fails on the caller's own write. A refused connection also counts, so a genuine
/// conflict after one is reported as `Storage`.
///
/// Counted at transmission because aws-smithy-runtime before 1.16.2 skips `read_after_attempt`
/// when an attempt times out.
#[derive(Clone, Debug, Default)]
struct Undecided(Arc<AtomicUsize>);
impl Intercept for Undecided {
    fn name(&self) -> &'static str {
        "KeyloomUndecided"
    }
    fn read_before_transmit(
        &self,
        _: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn read_after_transmit(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        if context.response().status().is_client_error() {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
        Ok(())
    }
}
impl Undecided {
    fn error<E>(&self, e: SdkError<E>, rejected: fn(&E) -> bool) -> Error
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        if e.as_service_error().is_some_and(rejected) && self.0.load(Ordering::Relaxed) == 0 {
            Error::Conflict
        } else {
            Error::storage(e)
        }
    }
}

impl<T> Dynamo<T> {
    pub fn new(client: Client, table: impl Into<String>) -> Self {
        Self {
            client,
            table: table.into(),
            project: Box::new(|_| Ok(Vec::new())),
            typed: false,
        }
    }
    /// Writes the payload as typed attributes, see [`DynamoDbTyped`]. Reads accept both forms anyway.
    pub fn with_typed_attributes(self) -> Self {
        Self {
            typed: true,
            ..self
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
        let Some(mut data) = r.item else {
            return Ok(None);
        };
        let rev = text(&data, "rev")?.to_owned();
        let value = match data.remove("payload") {
            Some(Av::S(text)) => JsonText(LIMITS).unmarshal(text)?,
            Some(map @ Av::M(_)) => from_typed(from_attribute(map)?)?,
            _ => return Err(Error::Corrupt),
        };
        Ok(Some((value, rev)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<String> {
        let rev = nonce();
        let mut item = key(k);
        // `size` counts strings only.
        let (payload, map_bytes) = if self.typed {
            let (text, typed, bytes) = TYPED.typed(t)?;
            TYPED.prove(t, &text, || from_typed(typed.clone()))?;
            (to_attribute(typed), bytes)
        } else {
            (Av::S(JsonText(LIMITS).marshal(t)?), 0)
        };
        item.insert("payload".into(), payload);
        item.insert("rev".into(), Av::S(rev.clone()));
        for (name, value) in (self.project)(t)? {
            if name.is_empty()
                || value.is_empty()
                || item.insert(name.into(), Av::S(value)).is_some()
            {
                return Err(Error::InvalidKey);
            }
        }
        LIMITS.fits(size(&item) + map_bytes)?;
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
        let undecided = Undecided::default();
        req.customize()
            .interceptor(undecided.clone())
            .send()
            .await
            .map_err(|e| undecided.error(e, PutItemError::is_conditional_check_failed_exception))?;
        Ok(rev)
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        let undecided = Undecided::default();
        self.client
            .delete_item()
            .table_name(&self.table)
            .set_key(Some(key(k)))
            .condition_expression("#rev = :v")
            .expression_attribute_names("#rev", "rev")
            .expression_attribute_values(":v", Av::S(v.clone()))
            .customize()
            .interceptor(undecided.clone())
            .send()
            .await
            .map_err(|e| {
                undecided.error(e, DeleteItemError::is_conditional_check_failed_exception)
            })?;
        Ok(())
    }
}

impl Connect for DynamoDb {
    type Connection = Client;
    type Adapter<T: Mapped> = Dynamo<T>;
    async fn open<T: Mapped>(client: &Client, table: &str) -> Result<Dynamo<T>> {
        Ok(Dynamo::new(client.clone(), table).with_projection(T::index_attributes))
    }
}
impl Connect for DynamoDbTyped {
    type Connection = Client;
    type Adapter<T: Mapped> = Dynamo<T>;
    async fn open<T: Mapped>(client: &Client, table: &str) -> Result<Dynamo<T>> {
        let adapter = DynamoDb::open(client, table).await?;
        Ok(adapter.with_typed_attributes())
    }
}
