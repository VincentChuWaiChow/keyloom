use crate::{
    Unencodable,
    model::{Match, sample},
    net,
};
use aws_sdk_dynamodb::{
    Client, Config,
    config::{
        BehaviorVersion, Builder, Credentials, Region,
        retry::{RetryConfig, RetryPartition},
        timeout::TimeoutConfig,
    },
    types::{AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType},
};
use keyloom::{Backend, Entity, Error, Repository, Result, aws::dynamodb::Dynamo};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::Write,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const ENGINE: &str = "127.0.0.1:18000";
const MUTATIONS: [&str; 3] = ["create", "replace", "delete"];

/// What happens to one request. Only `Throttled` is not executed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    /// The connection closes without an answer.
    Lost,
    /// The answer never comes and the connection stays open.
    Stalled,
    /// The connection closes inside the body of a 200 response.
    Cut,
    Internal,
    Throttled,
}

/// One-item table that evaluates the two conditions the adapter sends.
#[derive(Default)]
struct Table {
    item: Option<Value>,
    faults: VecDeque<Fault>,
    requests: usize,
}
impl Table {
    fn new(item: Option<Value>, faults: impl IntoIterator<Item = Fault>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            item,
            faults: faults.into_iter().collect(),
            requests: 0,
        }))
    }
    fn execute(&mut self, request: &net::Request) -> (u16, Value) {
        let input: Value = serde_json::from_slice(&request.body).unwrap();
        let read = request.head.contains("DynamoDB_20120810.GetItem");
        assert_eq!(input["ConsistentRead"] == true, read);
        assert_eq!(input["TableName"], "matches");
        let key = input.get("Key").unwrap_or(&input["Item"]);
        assert_eq!(
            (&key["pk"]["S"], &key["id"]["S"]),
            (&json!("M-1042"), &json!("MATCH"))
        );
        let rev = self.item.as_ref().map(|item| &item["rev"]);
        let holds = match input["ConditionExpression"].as_str() {
            None => true,
            Some("attribute_not_exists(#pk)") => rev.is_none(),
            Some("#rev = :v") => rev == Some(&input["ExpressionAttributeValues"][":v"]),
            Some(other) => panic!("unknown condition {other}"),
        };
        if !holds {
            return (400, error("ConditionalCheckFailedException"));
        }
        if request.head.contains("DynamoDB_20120810.PutItem") {
            self.item = Some(input["Item"].clone());
        } else if request.head.contains("DynamoDB_20120810.DeleteItem") {
            self.item = None;
        } else if let Some(item) = &self.item {
            return (200, json!({"Item": item}));
        }
        (200, json!({}))
    }
}

fn error(code: &str) -> Value {
    json!({"__type": format!("com.amazonaws.dynamodb.v20120810#{code}")})
}

fn stored(rev: &str) -> Value {
    json!({
        "pk": {"S": "M-1042"},
        "id": {"S": "MATCH"},
        "rev": {"S": rev},
        "payload": {"S": serde_json::to_string(&sample()).unwrap()},
    })
}

fn serve(table: &Arc<Mutex<Table>>) -> SocketAddr {
    let table = table.clone();
    net::listen(move |mut socket| {
        while let Some(request) = net::read_request(&mut socket) {
            let mut table = table.lock().unwrap();
            table.requests += 1;
            let fault = table.faults.pop_front();
            let (status, body) = match fault {
                Some(Fault::Throttled) => (400, error("ProvisionedThroughputExceededException")),
                _ => table.execute(&request),
            };
            let (status, body) = match fault {
                Some(Fault::Lost) => return,
                Some(Fault::Stalled) => continue,
                Some(Fault::Internal) => (500, error("InternalServerError")),
                _ => (status, body),
            };
            let body = body.to_string();
            let length = body.len() + usize::from(fault == Some(Fault::Cut));
            let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: {length}\r\n\r\n{body}");
            if socket.write_all(reply.as_bytes()).is_err() || fault == Some(Fault::Cut) {
                return;
            }
        }
    })
}

fn config(addr: SocketAddr) -> Builder {
    Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .endpoint_url(format!("http://{addr}"))
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new("local", "local", None, None, "local"))
}

/// Four attempts are the DynamoDB default, so only the pauses change. The default retry quota is
/// shared by the whole process, and one case could use up the retries of another.
fn quick(addr: SocketAddr) -> Builder {
    config(addr)
        .retry_config(
            RetryConfig::standard()
                .with_max_attempts(4)
                .with_max_backoff(Duration::from_millis(1)),
        )
        .retry_partition(RetryPartition::custom("failures").build())
}

fn adapter(config: Builder) -> Dynamo<Match> {
    Dynamo::new(Client::from_conf(config.build()), "matches")
}

/// Replace and delete expect revision `r1`.
async fn mutate(db: &Dynamo<Match>, operation: &str, value: &Match) -> Result<()> {
    let (key, rev) = (value.key()?, "r1".to_owned());
    match operation {
        "create" => db.write(&key, value, None).await.map(drop),
        "replace" => db.write(&key, value, Some(&rev)).await.map(drop),
        _ => db.remove(&key, &rev).await,
    }
}

#[tokio::test]
async fn lost_answer_to_a_committed_write_is_not_a_conflict() {
    let mut value = sample();
    value.score = 1;
    let payload = json!(serde_json::to_string(&value).unwrap());
    for faults in [
        vec![Fault::Lost],
        vec![Fault::Stalled],
        vec![Fault::Cut],
        vec![Fault::Internal],
        vec![Fault::Lost, Fault::Throttled],
        vec![Fault::Throttled, Fault::Lost],
    ] {
        for operation in MUTATIONS {
            let before = (operation != "create").then(|| stored("r1"));
            let table = Table::new(before, faults.clone());
            let mut config = quick(serve(&table));
            if faults == [Fault::Stalled] {
                let limit = Duration::from_millis(500);
                config = config.timeout_config(
                    TimeoutConfig::builder()
                        .operation_attempt_timeout(limit)
                        .build(),
                );
            }
            let result = mutate(&adapter(config), operation, &value).await;
            let table = table.lock().unwrap();
            assert!(
                matches!(result, Err(Error::Storage(_))),
                "{operation}, {faults:?}: {result:?}"
            );
            assert_eq!(table.requests, faults.len() + 1, "{operation}, {faults:?}");
            assert_eq!(
                table.item.as_ref().map(|item| &item["payload"]["S"]),
                (operation != "delete").then_some(&payload),
                "{operation}, {faults:?}: not committed"
            );
        }
    }
}

/// A read after the write could return the version of another client's write.
#[tokio::test]
async fn write_takes_its_version_from_the_answer() -> Result<()> {
    let table = Table::new(None, None);
    let repo = Repository::new(adapter(quick(serve(&table))));
    let mut item = repo.first_or_new(sample()).await?;
    repo.save(&mut item).await?;
    repo.save(&mut item).await?;
    assert_eq!(table.lock().unwrap().requests, 3, "a read and two writes");
    Ok(())
}

/// The rejected resend must not start another round, which would apply the change again.
#[tokio::test]
async fn lost_answer_ends_an_update_or_create() {
    for before in [None, Some(stored("r1"))] {
        let table = Table::new(before, None);
        let repo = Repository::new(adapter(quick(serve(&table))));
        // The change runs between the read and the write, so the fault hits the write.
        let change = |m: &mut Match| {
            m.score += 1;
            table.lock().unwrap().faults.push_back(Fault::Lost);
        };
        let result = repo.update_or_create(sample(), change).await.map(drop);
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
        assert_eq!(
            table.lock().unwrap().requests,
            3,
            "a read, a write, a resend"
        );
        let row = repo.first_or_fail(&sample().key().unwrap()).await.unwrap();
        assert_eq!(row.value.score, 1);
    }
}

#[tokio::test]
async fn rejected_condition_is_a_conflict_also_after_throttling() {
    for fault in [None, Some(Fault::Throttled)] {
        for operation in MUTATIONS {
            let table = Table::new(Some(stored("r2")), fault);
            let result = mutate(&adapter(quick(serve(&table))), operation, &sample()).await;
            let table = table.lock().unwrap();
            assert!(
                matches!(result, Err(Error::Conflict)),
                "{operation}, {fault:?}: {result:?}"
            );
            assert_eq!(table.requests, 1 + usize::from(fault.is_some()));
            assert_eq!(table.item, Some(stored("r2")), "{operation}, {fault:?}");
        }
    }
}

#[tokio::test]
async fn read_survives_one_failed_attempt() -> Result<()> {
    for fault in [Fault::Lost, Fault::Cut, Fault::Internal, Fault::Throttled] {
        let table = Table::new(Some(stored("r1")), Some(fault));
        let row = adapter(quick(serve(&table))).read(&sample().key()?).await?;
        assert_eq!(row, Some((sample(), "r1".into())), "{fault:?}");
        assert_eq!(table.lock().unwrap().requests, 2, "{fault:?}");
    }
    Ok(())
}

async fn every_operation_is_a_storage_error(case: &str, addr: SocketAddr) -> Result<()> {
    let db = adapter(quick(addr));
    let row = db.read(&sample().key()?).await;
    assert!(matches!(row, Err(Error::Storage(_))), "{case}: {row:?}");
    for operation in MUTATIONS {
        let result = mutate(&db, operation, &sample()).await;
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{operation}, {case}: {result:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn provider_failure_is_a_storage_error() -> Result<()> {
    every_operation_is_a_storage_error("refused", net::unreachable()).await?;
    let coded = |status, code| Some((status, error(code).to_string()));
    for (case, reply) in [
        ("closed", None),
        ("denied", coded(400, "AccessDeniedException")),
        ("no table", coded(400, "ResourceNotFoundException")),
        ("transaction", coded(400, "TransactionConflictException")),
        (
            "throttled",
            coded(400, "ProvisionedThroughputExceededException"),
        ),
        ("internal error", coded(500, "InternalServerError")),
        ("unavailable", Some((503, "<html>".into()))),
        ("HTML", Some((200, "<html>".into()))),
        ("cut JSON", Some((200, r#"{"Item":{"pk":"#.into()))),
    ] {
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let addr = net::http(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            reply.clone().map(|(status, body)| (status, body.into()))
        });
        every_operation_is_a_storage_error(case, addr).await?;
        assert!(requests.load(Ordering::Relaxed) >= 4, "{case}: no request");
    }
    Ok(())
}

#[tokio::test]
async fn malformed_item_is_corrupt_and_malformed_payload_is_a_json_error() -> Result<()> {
    let string = |s: &str| Some(json!({"S": s}));
    let map = |name: &str, kind: &str, v: Value| Some(json!({"M": {name: {kind: v}}}));
    let number = Some(json!({"N": "1"}));
    for (field, value, corrupt) in [
        ("payload", None, true),
        ("payload", number.clone(), true),
        ("rev", None, true),
        ("rev", number, true),
        ("payload", string("{"), false),
        ("payload", string(r#"{"match_id":"M-1042"}"#), false),
        ("payload", map("match_id", "S", json!("M-1042")), false),
        ("payload", map("score", "N", json!("x")), true),
        ("payload", map("score", "NS", json!(["1"])), true),
        ("payload", map("score", "SS", json!(["a"])), true),
        ("payload", map("score", "BS", json!(["MQ=="])), true),
        ("payload", map("score", "B", json!("MQ==")), true),
        ("payload", Some(json!({"L": []})), true),
    ] {
        let case = format!("{field} = {value:?}");
        let mut item = stored("r1");
        match value {
            Some(value) => item[field] = value,
            None => drop(item.as_object_mut().unwrap().remove(field)),
        }
        let table = Table::new(Some(item), None);
        let row = adapter(quick(serve(&table))).read(&sample().key()?).await;
        match row {
            Err(Error::Corrupt) if corrupt => {}
            Err(Error::Json(_)) if !corrupt => {}
            other => panic!("{case}: {other:?}"),
        }
    }
    Ok(())
}

/// Another program may already write typed attributes.
#[tokio::test]
async fn typed_attributes_are_read() -> Result<()> {
    let game = sample();
    let text = |s: &str| json!({"S": s});
    let mut item = stored("r1");
    item["payload"] = json!({"M": {
        "match_id": text(&game.match_id),
        "score": {"N": format!("{}.0", game.score)},
        "group": {"M": {
            "tournament": text(&game.group.tournament),
            "region": text(&game.group.region),
            "bracket": text(&game.group.bracket),
            "round": text(&game.group.round),
        }},
    }});
    let table = Table::new(Some(item), None);
    let row = adapter(quick(serve(&table))).read(&game.key()?).await?;
    assert_eq!(row, Some((game, "r1".to_owned())));
    Ok(())
}

#[tokio::test]
async fn value_that_cannot_be_encoded_is_not_sent() -> Result<()> {
    let table = Table::new(None, None);
    let client = Client::from_conf(quick(serve(&table)).build());
    let value = Unencodable::new();
    for db in [
        Dynamo::new(client.clone(), "matches"),
        Dynamo::new(client, "matches").with_typed_attributes(),
    ] {
        for expected in [None, Some(&"r1".to_owned())] {
            let result = db.write(&value.key()?, &value, expected).await;
            assert!(
                matches!(result, Err(Error::Unstorable { .. })),
                "{result:?}"
            );
        }
    }
    assert_eq!(table.lock().unwrap().requests, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
async fn lost_answer_from_a_real_engine_is_reconciled_by_reading() -> Result<()> {
    let client = Client::from_conf(config(ENGINE.parse().unwrap()).build());
    let table = format!("test_{}", uuid::Uuid::new_v4().simple());
    let mut create = client
        .create_table()
        .table_name(&table)
        .billing_mode(BillingMode::PayPerRequest);
    for (name, kind) in [("pk", KeyType::Hash), ("id", KeyType::Range)] {
        create = create
            .key_schema(
                KeySchemaElement::builder()
                    .attribute_name(name)
                    .key_type(kind)
                    .build()
                    .unwrap(),
            )
            .attribute_definitions(
                AttributeDefinition::builder()
                    .attribute_name(name)
                    .attribute_type(ScalarAttributeType::S)
                    .build()
                    .unwrap(),
            );
    }
    create.send().await.map_err(Error::storage)?;
    let repo = Repository::<Match, _>::new(Dynamo::new(client.clone(), &table));
    let outcomes: Result<Vec<_>> = async {
        let mut outcomes = Vec::new();
        for operation in MUTATIONS {
            let proxy = net::Proxy::new(ENGINE);
            let lossy = Client::from_conf(config(proxy.addr).build());
            let lossy = Repository::new(Dynamo::new(lossy, &table));
            let row = repo.get(&sample().key()?).await?;
            proxy.lose(if operation == "delete" {
                "DynamoDB_20120810.DeleteItem"
            } else {
                "DynamoDB_20120810.PutItem"
            });
            let result = match row {
                None => lossy.create(&sample()).await,
                Some(mut row) if operation == "replace" => {
                    row.value.score = 1;
                    lossy.replace(&row).await
                }
                Some(row) => lossy.delete(&row).await,
            };
            let score = repo.get(&sample().key()?).await?.map(|row| row.value.score);
            outcomes.push((operation, result, proxy.lost(), score));
        }
        Ok(outcomes)
    }
    .await;
    client
        .delete_table()
        .table_name(&table)
        .send()
        .await
        .map_err(Error::storage)?;
    for ((operation, result, lost, score), committed) in
        outcomes?.into_iter().zip([Some(0), Some(1), None])
    {
        assert_eq!(lost, 1, "{operation}");
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{operation}: {result:?}"
        );
        assert_eq!(score, committed, "{operation}");
    }
    Ok(())
}
