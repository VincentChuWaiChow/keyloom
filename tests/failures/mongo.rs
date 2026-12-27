use crate::{
    model::{Match, sample},
    net,
};
use keyloom::{Backend, Entity, Error, Key, Repository, Result, mongo::Mongo};
use mongodb::{
    Client,
    bson::{self, Document, doc},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Display,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::{Arc, Mutex},
};

const WRITES: [&str; 3] = ["insert", "update", "delete"];

/// Every command except the handshake, in the order the server read them.
type Log = Arc<Mutex<Vec<Document>>>;

/// Gives each command the next reply. `None` closes the connection after the command was read,
/// and so does a command beyond the last reply.
fn server(replica_set: bool, replies: Vec<Option<Document>>) -> (SocketAddr, Log) {
    let log = Log::default();
    let seen = log.clone();
    let replies = Mutex::new(replies.into_iter());
    let addr = net::listen(move |mut socket| {
        while let Some(command) = read_command(&mut socket) {
            // The driver keeps this name until a server announces `helloOk`.
            let reply = if command.contains_key("isMaster") {
                doc! {
                    "ok": 1, "ismaster": true, "setName": replica_set.then_some("rs"),
                    "logicalSessionTimeoutMinutes": 30, "maxWireVersion": 21,
                    "maxBsonObjectSize": 16_777_216, "maxMessageSizeBytes": 48_000_000,
                }
            } else {
                seen.lock().unwrap().push(command);
                let Some(reply) = replies.lock().unwrap().next().flatten() else {
                    return;
                };
                reply
            };
            let body = bson::to_vec(&reply).unwrap();
            // Header (length, ids, OP_MSG), flags and one section of kind 0.
            let head = [21 + body.len() as i32, 0, 0, 2013, 0].map(i32::to_le_bytes);
            if socket
                .write_all(&[head.as_flattened(), &[0], &body].concat())
                .is_err()
            {
                return;
            }
        }
    });
    (addr, log)
}

/// Inserted documents follow the command in a section of their own, which is skipped.
fn read_command(socket: &mut TcpStream) -> Option<Document> {
    let mut head = [0; 21];
    socket.read_exact(&mut head).ok()?;
    let length = i32::from_le_bytes(head[..4].try_into().unwrap());
    let mut body = vec![0; length as usize - head.len()];
    socket.read_exact(&mut body).ok()?;
    Some(Document::from_reader(&mut &body[..]).unwrap())
}

async fn connect(addr: impl Display, options: &str, collection: &str) -> Mongo {
    let uri = format!("mongodb://{addr}/?directConnection=true{options}");
    let client = Client::with_uri_str(uri).await.unwrap();
    Mongo(client.database("keyloom_test").collection(collection))
}

async fn write(db: &Mongo, command: &str) -> Result<()> {
    let (key, rev) = (sample().key()?, "1".to_owned());
    match command {
        "insert" => db.write(&key, &sample(), None).await.map(drop),
        "update" => db.write(&key, &sample(), Some(&rev)).await.map(drop),
        _ => Backend::<Match>::remove(db, &key, &rev).await,
    }
}

/// The result of one write and every command the server saw for it.
async fn attempt(
    command: &str,
    replica_set: bool,
    options: &str,
    replies: Vec<Option<Document>>,
) -> (Result<()>, Vec<Document>) {
    let (addr, log) = server(replica_set, replies);
    let result = write(&connect(addr, options, "matches").await, command).await;
    let seen = log.lock().unwrap().clone();
    for command_seen in &seen {
        assert!(command_seen.contains_key(command), "{seen:?}");
        // An insert carries no filter. It relies on the unique `_id`.
        if let Ok(statements) = command_seen.get_array(format!("{command}s")) {
            let statement = statements[0].as_document().unwrap();
            let current = doc! {"_id": "M-1042#MATCH", "rev": "1"};
            assert_eq!(statement.get_document("q"), Ok(&current));
            assert!(!statement.contains_key("upsert"), "{statement}");
        }
    }
    (result, seen)
}

fn applied() -> Document {
    doc! {"ok": 1, "n": 1, "nModified": 1}
}

fn row() -> Document {
    doc! {"_id": "M-1042#MATCH", "payload": bson::to_bson(&sample()).unwrap(), "rev": "1"}
}

fn found(rows: &[Document]) -> Document {
    doc! {"ok": 1, "cursor": {"id": 0_i64, "ns": "keyloom_test.matches", "firstBatch": rows}}
}

#[tokio::test]
async fn failed_conditions_are_conflicts() {
    let unmatched = doc! {"ok": 1, "n": 0, "nModified": 0};
    let duplicate = doc! {"ok": 1, "n": 0, "writeErrors": [{"index": 0, "code": 11000}]};
    let refused = doc! {"ok": 0, "code": 11000};
    for (command, reply) in [
        ("insert", &duplicate),
        ("insert", &refused),
        ("update", &duplicate),
        ("update", &refused),
        ("update", &unmatched),
        ("delete", &unmatched),
    ] {
        let (result, seen) = attempt(command, false, "", vec![Some(reply.clone())]).await;
        assert!(
            matches!(result, Err(Error::Conflict)),
            "{command}, {reply}: {result:?}"
        );
        assert_eq!(seen.len(), 1, "{command}, {reply}");
    }
}

#[tokio::test]
async fn other_rejections_and_unconfirmed_writes_are_storage_errors() {
    // The primary applied this write, but it can still be rolled back.
    let mut unconfirmed = applied();
    unconfirmed.insert("writeConcernError", doc! {"code": 64});
    for reply in [
        doc! {"ok": 0, "code": 13, "codeName": "Unauthorized"},
        doc! {"ok": 0, "code": 10107, "codeName": "NotWritablePrimary"},
        doc! {"ok": 0, "code": 112, "codeName": "WriteConflict"},
        doc! {"ok": 1, "n": 0, "writeErrors": [{"index": 0, "code": 121}]},
        doc! {"ok": 1},
        unconfirmed,
    ] {
        for command in WRITES {
            let (result, seen) = attempt(command, false, "", vec![Some(reply.clone())]).await;
            assert!(
                matches!(result, Err(Error::Storage(_))),
                "{command}, {reply}: {result:?}"
            );
            assert_eq!(seen.len(), 1, "{command}, {reply}");
        }
    }
}

#[tokio::test]
async fn lost_response_is_a_storage_error() {
    for (replica_set, options) in [(false, ""), (true, "&retryWrites=false")] {
        for command in WRITES {
            // A second attempt would succeed and hide the unknown outcome.
            let replies = vec![None, Some(applied())];
            let (result, seen) = attempt(command, replica_set, options, replies).await;
            assert!(
                matches!(result, Err(Error::Storage(_))),
                "{command}, replica set {replica_set}: {result:?}"
            );
            assert_eq!(seen.len(), 1, "{command}, replica set {replica_set}");
        }
    }
}

/// A replica set recognizes a repeated session and transaction number and answers with the
/// result of the first attempt, so the resent write cannot conflict with itself.
#[tokio::test]
async fn replica_set_write_is_resent_once_as_the_same_transaction() {
    for reply in [Some(applied()), None] {
        // The driver waits up to 500 ms before it reconnects.
        let attempts = WRITES.map(|command| {
            let replies = vec![None, reply.clone(), Some(applied())];
            tokio::spawn(attempt(command, true, "", replies))
        });
        for (command, handle) in WRITES.into_iter().zip(attempts) {
            let (result, seen) = handle.await.unwrap();
            if reply.is_some() {
                assert!(result.is_ok(), "{command}: {result:?}");
            } else {
                assert!(
                    matches!(result, Err(Error::Storage(_))),
                    "{command} lost twice: {result:?}"
                );
            }
            let [first, second] = &seen[..] else {
                panic!("{command}: {seen:?}");
            };
            for field in ["lsid", "txnNumber"] {
                assert!(first.contains_key(field), "{command} without {field}");
                assert_eq!(first.get(field), second.get(field), "{command}, {field}");
            }
        }
    }
}

/// The driver does not report the first attempt, so the adapter cannot tell. The specification
/// tells hosts to set `retryWrites=false` for a server that might not recognize the repeat.
#[tokio::test]
async fn unrecognized_repeat_is_still_a_false_conflict() {
    let duplicate = doc! {"ok": 1, "n": 0, "writeErrors": [{"index": 0, "code": 11000}]};
    let unmatched = doc! {"ok": 1, "n": 0, "nModified": 0};
    let attempts = WRITES.map(|command| {
        let rejection = if command == "insert" {
            &duplicate
        } else {
            &unmatched
        };
        let replies = vec![None, Some(rejection.clone())];
        (command, tokio::spawn(attempt(command, true, "", replies)))
    });
    for (command, handle) in attempts {
        let (result, seen) = handle.await.unwrap();
        assert!(
            matches!(result, Err(Error::Conflict)),
            "{command}: {result:?}"
        );
        assert_eq!(seen.len(), 2, "{command}");
    }
}

#[tokio::test]
async fn unreadable_records_are_errors_and_never_absent() {
    let without = |field| {
        let mut row = row();
        row.remove(field);
        found(&[row])
    };
    let with = |field, value: bson::Bson| {
        let mut row = row();
        row.insert(field, value);
        found(&[row])
    };
    let other = doc! {"match_id": "M-1042"};
    for (case, reply, corrupt) in [
        ("no payload", without("payload"), true),
        ("no rev", without("rev"), true),
        ("numeric rev", with("rev", 1.into()), true),
        (
            "payload of another shape",
            with("payload", other.into()),
            false,
        ),
        ("denied", doc! {"ok": 0, "code": 13}, false),
        ("no cursor", doc! {"ok": 1}, false),
        ("no status", doc! {}, false),
    ] {
        let (addr, log) = server(false, vec![Some(reply)]);
        let db = connect(addr, "", "matches").await;
        let result = Backend::<Match>::read(&db, &sample().key().unwrap()).await;
        let expected = match result {
            Err(Error::Corrupt) => corrupt,
            Err(Error::Storage(_)) => !corrupt,
            _ => false,
        };
        assert!(expected, "{case}: {result:?}");
        assert_eq!(log.lock().unwrap().len(), 1, "{case}");
    }
}

#[tokio::test]
async fn lost_read_is_repeated_once() -> Result<()> {
    for (reply, expected) in [(Some(found(&[row()])), true), (None, false)] {
        let (addr, log) = server(false, vec![None, reply, Some(found(&[]))]);
        let db = connect(addr, "", "matches").await;
        let result = Backend::<Match>::read(&db, &sample().key()?).await;
        if expected {
            assert_eq!(result?, Some((sample(), "1".to_owned())));
        } else {
            assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
        }
        assert_eq!(log.lock().unwrap().len(), 2, "answered {expected}");
    }
    Ok(())
}

/// BSON has no unsigned 64-bit integer.
#[derive(Serialize, Deserialize)]
struct Huge(u64);
impl Entity for Huge {
    fn key(&self) -> Result<Key> {
        sample().key()
    }
}

#[tokio::test]
async fn value_that_cannot_be_encoded_is_not_sent() -> Result<()> {
    let (addr, log) = server(false, vec![]);
    let db = connect(addr, "", "matches").await;
    let result = db.write(&sample().key()?, &Huge(u64::MAX), None).await;
    assert!(
        matches!(result, Err(Error::Unstorable { .. })),
        "{result:?}"
    );
    assert!(log.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn unreachable_server_is_a_storage_error() -> Result<()> {
    let options = "&serverSelectionTimeoutMS=50";
    let db = connect(net::unreachable(), options, "matches").await;
    for command in WRITES {
        let result = write(&db, command).await;
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{command}: {result:?}"
        );
    }
    let result = Backend::<Match>::read(&db, &sample().key()?).await;
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires local MongoDB at 127.0.0.1:27018"]
async fn committed_write_with_a_lost_response_shows_up_when_read_back() -> Result<()> {
    const ENGINE: &str = "127.0.0.1:27018";
    let collection = format!("test_{}", uuid::Uuid::new_v4().simple());
    let healthy = Repository::new(connect(ENGINE, "", &collection).await);
    let key = sample().key()?;
    let mut changed = sample();
    changed.score = 1;
    for (command, committed) in [
        ("insert", Some(sample())),
        ("update", Some(changed.clone())),
        ("delete", None),
    ] {
        let row = healthy.get(&key).await?;
        let proxy = net::Proxy::new(ENGINE);
        let repo = Repository::<Match, _>::new(connect(proxy.addr, "", &collection).await);
        proxy.lose(command);
        let result = match (command, row) {
            ("update", Some(mut row)) => {
                row.value = changed.clone();
                repo.replace(&row).await
            }
            ("delete", Some(row)) => repo.delete(&row).await,
            _ => repo.create(&sample()).await,
        };
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{command}: {result:?}"
        );
        assert_eq!(proxy.lost(), 1, "{command}");
        let current = healthy.get(&key).await?.map(|row| row.value);
        assert_eq!(current, committed, "{command}");
    }
    let collection = &healthy.backend().0;
    collection.drop().await.map_err(Error::storage)
}
