use crate::{
    Unencodable,
    model::{Match, sample},
    net,
};
use gcloud_sdk::prost::Message;
use h2::Reason;
use keyloom::{Backend, Entity, Error, Result};
use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};

const MUTATIONS: [&str; 3] = ["create", "replace", "delete"];

/// What the server does once it has read a whole request.
#[derive(Clone, Debug)]
enum Reply {
    /// Messages, then the gRPC status. Without a status the answer was cut off.
    Answer(Vec<Vec<u8>>, Option<&'static str>),
    Close,
    /// The client reports this as UNAVAILABLE, the code that retry policies usually act on.
    Refuse,
}
use Reply::{Answer, Close, Refuse};

fn answer(message: impl Message) -> Reply {
    Answer(vec![message.encode_to_vec()], Some("0"))
}
fn status(code: &'static str) -> Reply {
    Answer(vec![], Some(code))
}
/// Every way to lose the answer. The service would reject a resent request with `rejection`.
fn lost(done: impl Message, rejection: &[Reply]) -> Vec<Vec<Reply>> {
    // DEADLINE_EXCEEDED, INTERNAL, UNAVAILABLE and UNAUTHENTICATED.
    let codes = ["4", "13", "14", "16"].map(status);
    let cut_off = Answer(vec![done.encode_to_vec()], None);
    let fault = [&[Close, Refuse, cut_off], &codes[..]].concat();
    let script = |fault| [&[fault], rejection].concat();
    fault.into_iter().map(script).collect()
}

/// A gRPC server that gives the n-th request the n-th reply and repeats the last one. It also
/// returns the number of requests.
async fn serve(replies: Vec<Reply>) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let address = net::http2(move |_, respond| {
        let n = count.fetch_add(1, SeqCst);
        let (messages, status) = match replies.get(n).or(replies.last()).unwrap() {
            Close => return false,
            Refuse => {
                respond.send_reset(Reason::REFUSED_STREAM);
                return true;
            }
            Answer(messages, status) => (messages, status),
        };
        let head = http::Response::new(());
        let mut body = respond.send_response(head, false).unwrap();
        for message in messages {
            let mut frame = vec![0];
            frame.extend((message.len() as u32).to_be_bytes());
            frame.extend(message);
            body.send_data(Cursor::new(frame), false).unwrap();
        }
        if let Some(status) = status {
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", status.parse().unwrap());
            body.send_trailers(trailers).unwrap();
        } else {
            body.send_data(Cursor::default(), true).unwrap();
        }
        true
    });
    (address.await, requests)
}

async fn mutate<B: Backend<Match>>(db: &B, operation: &str, v: &B::Version) -> Result<()> {
    let key = sample().key()?;
    match operation {
        "create" => db.write(&key, &sample(), None).await,
        "replace" => db.write(&key, &sample(), Some(v)).await,
        _ => db.remove(&key, v).await,
    }
}
fn is_storage<T: std::fmt::Debug>(outcome: Result<T>, case: &str) {
    assert!(
        matches!(outcome, Err(Error::Storage(_))),
        "{case}: {outcome:?}"
    );
}
async fn always_fails<B: Backend<Match>>(db: B, v: &B::Version, case: &str) -> Result<()> {
    is_storage(db.read(&sample().key()?).await.map(|r| r.is_some()), case);
    for operation in MUTATIONS {
        is_storage(mutate(&db, operation, v).await, case);
    }
    Ok(())
}

async fn rejects_an_unencodable_value<B: Backend<Unencodable>>(db: B, v: B::Version) {
    let value = Unencodable::new();
    for expected in [None, Some(&v)] {
        let outcome = db.write(&value.key().unwrap(), &value, expected).await;
        assert!(matches!(outcome, Err(Error::Json(_))), "{outcome:?}");
    }
}

/// All gRPC codes but OK and ALREADY_EXISTS, which is a conflict for a Firestore create.
const FAILURES: [&str; 15] = [
    "1", "2", "3", "4", "5", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
];

#[cfg(feature = "firestore")]
mod firestore {
    use super::*;
    use gcloud_sdk::{
        GoogleApi,
        google::firestore::v1::{
            BatchGetDocumentsResponse, CommitResponse, Document, Value,
            batch_get_documents_response::Result as Lookup, firestore_client::FirestoreClient,
            value::ValueType,
        },
        google_cloud_auth::credentials::anonymous,
        prost_types::Timestamp,
    };
    use keyloom::gcp::firestore::Firestore;

    const V1: Timestamp = Timestamp {
        seconds: 1,
        nanos: 0,
    };

    async fn adapter(address: &str) -> Firestore {
        let client = GoogleApi::from_function_with_credentials(
            FirestoreClient::new,
            format!("http://{address}"),
            None,
            anonymous::Builder::new().build(),
        );
        let database = "projects/keyloom-local/databases/(default)";
        Firestore::new(client.await.unwrap(), database, "any")
    }
    fn lookup(result: Option<Lookup>) -> Reply {
        answer(BatchGetDocumentsResponse {
            result,
            ..Default::default()
        })
    }
    fn found(payload: Option<ValueType>, seconds: Option<i64>) -> Reply {
        let value = |value_type| Value {
            value_type: Some(value_type),
        };
        lookup(Some(Lookup::Found(Document {
            fields: payload
                .map(|p| ("payload".into(), value(p)))
                .into_iter()
                .collect(),
            update_time: seconds.map(|seconds| Timestamp { seconds, nanos: 0 }),
            ..Default::default()
        })))
    }
    fn stored(seconds: i64) -> Reply {
        let payload = serde_json::to_string(&sample()).unwrap();
        found(Some(ValueType::StringValue(payload)), Some(seconds))
    }

    #[tokio::test]
    async fn firestore_conflict_needs_a_rejection_of_the_only_attempt() {
        let missing = || lookup(Some(Lookup::Missing(String::new())));
        for (operation, code, now) in [
            ("create", "6", stored(2)),
            ("replace", "9", stored(2)),
            ("replace", "5", missing()),
            ("delete", "9", stored(2)),
            ("delete", "5", missing()),
        ] {
            let rejection = [status(code), now];
            let (address, _) = serve(rejection.to_vec()).await;
            let outcome = mutate(&adapter(&address).await, operation, &V1).await;
            assert!(
                matches!(outcome, Err(Error::Conflict)),
                "{operation}: {outcome:?}"
            );
            for replies in lost(CommitResponse::default(), &rejection) {
                let case = format!("{operation}, {:?}", replies[0]);
                let (address, requests) = serve(replies).await;
                is_storage(
                    mutate(&adapter(&address).await, operation, &V1).await,
                    &case,
                );
                assert_eq!(requests.load(SeqCst), 1, "{case}");
            }
        }
    }
    #[tokio::test]
    async fn firestore_provider_failure_is_a_storage_error() -> Result<()> {
        for code in FAILURES {
            let (address, requests) = serve(vec![status(code)]).await;
            always_fails(adapter(&address).await, &V1, code).await?;
            // The codes of a stale token cause a read after a replace and a delete.
            let reads = if ["5", "9"].contains(&code) { 2 } else { 0 };
            assert_eq!(requests.load(SeqCst), 4 + reads, "{code}");
        }
        // The outage ends before the adapter reads, and the caller's version is still current.
        // ALREADY_EXISTS has a meaning only for a create.
        for (code, count) in [("9", 2), ("5", 2), ("6", 1)] {
            for operation in ["replace", "delete"] {
                let (address, requests) = serve(vec![status(code), stored(1)]).await;
                let outcome = mutate(&adapter(&address).await, operation, &V1).await;
                is_storage(outcome, &format!("{operation}, brief {code}"));
                assert_eq!(requests.load(SeqCst), count, "{operation}, brief {code}");
            }
        }
        // The client connects when it is built, so the endpoint goes away afterwards.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let db = adapter(&listener.local_addr().unwrap().to_string()).await;
        drop(listener);
        always_fails(db, &V1, "unreachable").await
    }
    #[tokio::test]
    async fn firestore_malformed_document() -> Result<()> {
        let text = |s: &str| Some(ValueType::StringValue(s.into()));
        for (reply, corrupt) in [
            (status("0"), true),
            (lookup(None), true),
            (found(None, Some(1)), true),
            (found(Some(ValueType::IntegerValue(1)), Some(1)), true),
            (found(text("{}"), None), true),
            (found(text("{"), Some(1)), false),
            (found(text("{}"), Some(1)), false),
        ] {
            let case = format!("{reply:?}");
            let (address, _) = serve(vec![reply]).await;
            let row: Result<Option<(Match, _)>> =
                adapter(&address).await.read(&sample().key()?).await;
            match row {
                Err(Error::Corrupt) if corrupt => {}
                Err(Error::Json(_)) if !corrupt => {}
                other => panic!("{case}: {other:?}"),
            }
        }
        // Without a version, the read after a rejection cannot show that the condition failed.
        let (address, _) = serve(vec![status("9"), found(text("{}"), None)]).await;
        let outcome = mutate(&adapter(&address).await, "replace", &V1).await;
        assert!(matches!(outcome, Err(Error::Corrupt)), "{outcome:?}");
        Ok(())
    }
    #[tokio::test]
    async fn firestore_unencodable_value_is_never_sent() {
        let (address, requests) = serve(vec![answer(CommitResponse::default())]).await;
        rejects_an_unencodable_value(adapter(&address).await, V1).await;
        assert_eq!(requests.load(SeqCst), 0);
    }
}

#[cfg(feature = "bigtable-emulator")]
mod bigtable {
    use super::*;
    use bigtable_rs::{
        bigtable::BigTableConnection,
        google::bigtable::v2::{
            CheckAndMutateRowResponse, ReadRowsResponse,
            read_rows_response::{CellChunk, cell_chunk::RowStatus},
        },
    };
    use keyloom::gcp::bigtable::Bigtable;
    use std::time::Duration;

    fn adapter(address: &str) -> Bigtable {
        let timeout = Some(Duration::from_secs(10));
        let connection =
            BigTableConnection::new_with_emulator(address, "local", "local", false, 1, timeout);
        Bigtable::new(connection.unwrap().client(), "any", "match", "")
    }
    fn matched(predicate_matched: bool) -> CheckAndMutateRowResponse {
        CheckAndMutateRowResponse { predicate_matched }
    }
    fn row(cells: &[(&str, &[u8])], committed: bool) -> ReadRowsResponse {
        let chunk = |(i, (column, value)): (usize, &(&str, &[u8]))| CellChunk {
            row_key: b"M-1042#MATCH".into(),
            family_name: Some("match".into()),
            qualifier: Some(column.as_bytes().into()),
            value: value.to_vec(),
            row_status: (committed && i + 1 == cells.len()).then_some(RowStatus::CommitRow(true)),
            ..Default::default()
        };
        ReadRowsResponse {
            chunks: cells.iter().enumerate().map(chunk).collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn bigtable_conflict_needs_a_rejection_of_the_only_attempt() {
        for operation in MUTATIONS {
            let exists = operation == "create";
            let rejection = [answer(matched(exists))];
            let (address, _) = serve(rejection.to_vec()).await;
            let outcome = mutate(&adapter(&address), operation, &"1".into()).await;
            assert!(
                matches!(outcome, Err(Error::Conflict)),
                "{operation}: {outcome:?}"
            );
            for replies in lost(matched(!exists), &rejection) {
                let case = format!("{operation}, {:?}", replies[0]);
                let (address, requests) = serve(replies).await;
                is_storage(
                    mutate(&adapter(&address), operation, &"1".into()).await,
                    &case,
                );
                assert_eq!(requests.load(SeqCst), 1, "{case}");
            }
        }
    }
    #[tokio::test]
    async fn bigtable_provider_failure_is_a_storage_error() -> Result<()> {
        for code in FAILURES.into_iter().chain(["6"]) {
            let (address, requests) = serve(vec![status(code)]).await;
            always_fails(adapter(&address), &"1".into(), code).await?;
            assert_eq!(requests.load(SeqCst), 4, "{code}");
        }
        let address = net::unreachable().to_string();
        always_fails(adapter(&address), &"1".into(), "unreachable").await
    }
    #[tokio::test]
    async fn bigtable_malformed_row() -> Result<()> {
        let payload = serde_json::to_vec(&sample())?;
        let (body, rev) = (("payload", &payload[..]), ("rev", &b"1"[..]));
        for (reply, expected) in [
            (answer(row(&[body], true)), "Corrupt"),
            (answer(row(&[rev], true)), "Corrupt"),
            (answer(row(&[body, ("rev", b"\xff")], true)), "Corrupt"),
            (answer(row(&[("payload", b"{"), rev], true)), "Json"),
            (answer(row(&[("payload", b"{}"), rev], true)), "Json"),
            // An answer that stops early is neither a record nor a missing one.
            (answer(row(&[body, rev], false)), "Storage"),
            (
                Answer(vec![row(&[body, rev], true).encode_to_vec()], None),
                "Storage",
            ),
        ] {
            let case = format!("{reply:?}");
            let (address, _) = serve(vec![reply]).await;
            let row: Result<Option<(Match, _)>> = adapter(&address).read(&sample().key()?).await;
            let error = format!("{:?}", row.unwrap_err());
            assert!(error.starts_with(expected), "{case}: {error}");
        }
        Ok(())
    }
    /// The service may split one row over several messages.
    #[tokio::test]
    async fn bigtable_reads_a_split_row() -> Result<()> {
        let payload = serde_json::to_vec(&sample())?;
        let (start, end) = payload.split_at(10);
        let mut first = row(&[("payload", start)], false);
        first.chunks[0].value_size = payload.len() as i32;
        let rest = [
            CellChunk {
                value: end.into(),
                ..Default::default()
            },
            CellChunk {
                qualifier: Some(b"rev".into()),
                value: b"1".into(),
                row_status: Some(RowStatus::CommitRow(true)),
                ..Default::default()
            },
        ];
        let mut messages = vec![first.encode_to_vec()];
        messages.extend(rest.map(|chunk| {
            let chunks = vec![chunk];
            let message = ReadRowsResponse {
                chunks,
                ..Default::default()
            };
            message.encode_to_vec()
        }));
        let (address, _) = serve(vec![Answer(messages, Some("0"))]).await;
        let row: Option<(Match, _)> = adapter(&address).read(&sample().key()?).await?;
        assert_eq!(row.unwrap(), (sample(), "1".into()));
        Ok(())
    }
    #[tokio::test]
    async fn bigtable_unencodable_value_is_never_sent() {
        let (address, requests) = serve(vec![answer(matched(false))]).await;
        rejects_an_unencodable_value(adapter(&address), "1".into()).await;
        assert_eq!(requests.load(SeqCst), 0);
    }
}
