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
    sync::{Arc, Mutex},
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

/// The bodies of the requests that a server has read.
type Requests = Arc<Mutex<Vec<Vec<u8>>>>;
fn decode<M: Message + Default>(requests: &Requests) -> Vec<M> {
    let requests = requests.lock().unwrap();
    // Five bytes come before each gRPC message.
    let decode = |body: &Vec<u8>| M::decode(&body[5..]).unwrap();
    requests.iter().map(decode).collect()
}
/// A gRPC server that gives the n-th request the n-th reply and repeats the last one.
async fn serve(replies: Vec<Reply>) -> (String, Requests) {
    let requests = Requests::default();
    let log = requests.clone();
    let address = net::http2(move |request, respond| {
        let mut log = log.lock().unwrap();
        let reply = replies.get(log.len()).or(replies.last()).unwrap();
        log.push(request.body);
        let (messages, status) = match reply {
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
        "create" => db.write(&key, &sample(), None).await.map(drop),
        "replace" => db.write(&key, &sample(), Some(v)).await.map(drop),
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
        let outcome = outcome.map(drop);
        assert!(
            matches!(outcome, Err(Error::Unstorable { .. })),
            "{outcome:?}"
        );
    }
}

/// All gRPC codes but OK and the two that Firestore gives a meaning of their own, ALREADY_EXISTS and
/// ABORTED.
const FAILURES: [&str; 14] = [
    "1", "2", "3", "4", "5", "7", "8", "9", "11", "12", "13", "14", "15", "16",
];

#[cfg(feature = "firestore")]
mod firestore {
    use super::*;
    use gcloud_sdk::{
        GoogleApi,
        google::firestore::v1::{
            BatchGetDocumentsResponse, CommitRequest, CommitResponse, Document, Value, WriteResult,
            batch_get_documents_response::Result as Lookup,
            firestore_client::FirestoreClient,
            precondition::ConditionType::{Exists, UpdateTime},
            value::ValueType,
        },
        google_cloud_auth::credentials::anonymous,
        prost_types::Timestamp,
    };
    use keyloom::gcp::firestore::Firestore;

    /// Two versions can differ by less than a second.
    const fn version(n: i32) -> Timestamp {
        Timestamp {
            seconds: 1,
            nanos: n * 1000,
        }
    }
    const V1: Timestamp = version(1);
    const V2: Timestamp = version(2);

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
    fn found(payload: Option<ValueType>, n: Option<i32>) -> Reply {
        let value = |value_type| Value {
            value_type: Some(value_type),
        };
        lookup(Some(Lookup::Found(Document {
            fields: payload
                .map(|p| ("payload".into(), value(p)))
                .into_iter()
                .collect(),
            update_time: n.map(version),
            ..Default::default()
        })))
    }
    fn stored(n: i32) -> Reply {
        let payload = serde_json::to_string(&sample()).unwrap();
        found(Some(ValueType::StringValue(payload)), Some(n))
    }

    fn missing() -> Reply {
        lookup(Some(Lookup::Missing(String::new())))
    }
    /// The answer to a commit that gave the document this version.
    fn committed(update_time: Option<Timestamp>) -> CommitResponse {
        CommitResponse {
            write_results: vec![WriteResult {
                update_time,
                ..Default::default()
            }],
            // Not the version of the document, so the adapter must not use it.
            commit_time: Some(version(9)),
        }
    }

    /// Without its condition, a mutation would change another client's record.
    #[tokio::test]
    async fn firestore_sends_every_mutation_with_its_condition() -> Result<()> {
        let (address, requests) = serve(vec![answer(committed(Some(V2)))]).await;
        let db = adapter(&address).await;
        for operation in MUTATIONS {
            mutate(&db, operation, &V1).await?;
        }
        let conditions: Vec<_> = decode::<CommitRequest>(&requests)
            .into_iter()
            .flat_map(|commit| commit.writes)
            .map(|write| write.current_document.unwrap().condition_type.unwrap())
            .collect();
        assert_eq!(conditions, [Exists(false), UpdateTime(V1), UpdateTime(V1)]);
        Ok(())
    }
    #[tokio::test]
    async fn firestore_conflict_needs_a_rejection_of_the_only_attempt() {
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
            for replies in lost(committed(Some(V2)), &rejection) {
                let case = format!("{operation}, {:?}", replies[0]);
                let (address, requests) = serve(replies).await;
                is_storage(
                    mutate(&adapter(&address).await, operation, &V1).await,
                    &case,
                );
                assert_eq!(requests.lock().unwrap().len(), 1, "{case}");
            }
        }
    }
    /// ABORTED ends a commit that lost to other writers. It was not stored. The adapter sends it
    /// again while the condition holds, at most five times in total.
    #[tokio::test]
    async fn firestore_aborted_commit() {
        for operation in MUTATIONS {
            let (held, others) = match operation {
                "create" => (missing(), vec![stored(1)]),
                _ => (stored(1), vec![stored(2), missing()]),
            };
            let aborted = |times| vec![[status("10"), held.clone()]; times].concat();
            let mut cases = vec![
                (aborted(4), "Ok", 9),
                (aborted(5), "Err(Storage", 9),
                (vec![status("10"), status("14")], "Err(Storage", 2),
                (
                    vec![status("10"), held.clone(), status("14")],
                    "Err(Storage",
                    3,
                ),
                (vec![status("10"), found(None, None)], "Err(Corrupt", 2),
            ];
            for other in others {
                cases.push((vec![status("10"), other], "Err(Conflict", 2));
            }
            // Another writer wins before the commit is sent again.
            let sent_again = |code, then| vec![status("10"), held.clone(), status(code), then];
            if operation == "create" {
                cases.push((sent_again("6", stored(1)), "Err(Conflict", 3));
            } else {
                for code in ["5", "9"] {
                    cases.push((sent_again(code, stored(2)), "Err(Conflict", 4));
                    cases.push((sent_again(code, stored(1)), "Err(Storage", 4));
                }
            }
            for (mut replies, expected, count) in cases {
                let case = format!("{operation}, {replies:?}");
                replies.push(answer(committed(Some(V2))));
                let (address, requests) = serve(replies).await;
                let outcome = mutate(&adapter(&address).await, operation, &V1).await;
                let outcome = format!("{outcome:?}");
                assert!(outcome.starts_with(expected), "{case}: {outcome}");
                let requests = requests.lock().unwrap();
                assert_eq!(requests.len(), count, "{case}");
                // Every second request is a commit. A repeat equals the first, so it has the same
                // condition.
                let mut commits = requests.iter().step_by(2);
                assert!(commits.all(|c| *c == requests[0]), "{case}");
            }
        }
    }
    #[tokio::test]
    async fn firestore_write_takes_its_version_from_the_answer() -> Result<()> {
        for version in [Some(V2), None] {
            let (address, requests) = serve(vec![answer(committed(version))]).await;
            let db = adapter(&address).await;
            for expected in [None, Some(&V1)] {
                match (
                    db.write(&sample().key()?, &sample(), expected).await,
                    version,
                ) {
                    (Ok(stored), Some(version)) if stored == version => {}
                    // The write is stored, but nobody can use the record without a reload.
                    (Err(Error::Storage(_)), None) => {}
                    (outcome, _) => panic!("{version:?}: {outcome:?}"),
                }
            }
            mutate(&db, "delete", &V1).await?;
            assert_eq!(requests.lock().unwrap().len(), 3);
        }
        Ok(())
    }
    #[tokio::test]
    async fn firestore_provider_failure_is_a_storage_error() -> Result<()> {
        for code in FAILURES {
            let (address, requests) = serve(vec![status(code)]).await;
            always_fails(adapter(&address).await, &V1, code).await?;
            // The codes of a stale token cause a read after a replace and a delete.
            let reads = if ["5", "9"].contains(&code) { 2 } else { 0 };
            assert_eq!(requests.lock().unwrap().len(), 4 + reads, "{code}");
        }
        // The outage ends before the adapter reads, and the caller's version is still current.
        // ALREADY_EXISTS has a meaning only for a create.
        for (code, count) in [("9", 2), ("5", 2), ("6", 1)] {
            for operation in ["replace", "delete"] {
                let (address, requests) = serve(vec![status(code), stored(1)]).await;
                let outcome = mutate(&adapter(&address).await, operation, &V1).await;
                is_storage(outcome, &format!("{operation}, brief {code}"));
                assert_eq!(
                    requests.lock().unwrap().len(),
                    count,
                    "{operation}, brief {code}"
                );
            }
        }
        // The client connects when it is built, so the endpoint goes away afterwards.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let db = adapter(&listener.local_addr().unwrap().to_string()).await;
        drop(listener);
        always_fails(db, &V1, "unreachable").await
    }
    #[tokio::test]
    async fn firestore_reads_a_document_with_its_version() -> Result<()> {
        for (reply, expected) in [(stored(1), Some((sample(), V1))), (missing(), None)] {
            let (address, _) = serve(vec![reply]).await;
            let row = adapter(&address).await.read(&sample().key()?).await?;
            assert_eq!(row, expected);
        }
        Ok(())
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
        Ok(())
    }
    #[tokio::test]
    async fn firestore_unencodable_value_is_never_sent() {
        let (address, requests) = serve(vec![answer(committed(Some(V2)))]).await;
        rejects_an_unencodable_value(adapter(&address).await, V1).await;
        assert_eq!(requests.lock().unwrap().len(), 0);
    }
}

#[cfg(feature = "bigtable-emulator")]
mod bigtable {
    use super::*;
    use bigtable_rs::{
        bigtable::{BigTable, BigTableConnection},
        google::bigtable::v2::{
            CheckAndMutateRowRequest, CheckAndMutateRowResponse, ColumnRange, ReadRowsResponse,
            ValueRange,
            column_range::{EndQualifier, StartQualifier},
            mutation::Mutation,
            read_rows_response::{CellChunk, cell_chunk::RowStatus},
            row_filter::Filter,
            value_range::{EndValue, StartValue},
        },
    };
    use keyloom::{
        Database, TableNames,
        gcp::{
            CloudBigtable,
            bigtable::{Bigtable, BigtableInstance},
        },
    };
    use std::time::Duration;

    fn client(address: &str) -> BigTable {
        let timeout = Some(Duration::from_secs(10));
        let connection =
            BigTableConnection::new_with_emulator(address, "local", "local", false, 1, timeout);
        connection.unwrap().client()
    }
    fn adapter(address: &str) -> Bigtable {
        Bigtable::new(client(address), "any", "match", "")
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

    /// The emulator ignores app profiles, so only the request shows whether one is sent.
    #[tokio::test]
    async fn bigtable_request_has_the_settings_of_the_database() -> Result<()> {
        let (address, requests) = serve(vec![answer(matched(false))]).await;
        let instance = BigtableInstance::new(client(&address), "match", "single");
        let db = Database::<CloudBigtable>::new(instance, TableNames::affixed("eu_", ""));
        db.repository_here::<Match>()
            .await?
            .create(&sample())
            .await?;
        let request = decode::<CheckAndMutateRowRequest>(&requests).remove(0);
        assert_eq!(request.app_profile_id, "single");
        assert_eq!(
            request.table_name,
            "projects/local/instances/local/tables/eu_matches"
        );
        for mutation in request.false_mutations {
            let Some(Mutation::SetCell(cell)) = mutation.mutation else {
                panic!("a create only sets cells");
            };
            assert_eq!(cell.family_name, "match");
        }
        Ok(())
    }

    /// Without its predicate, a mutation would change another client's record.
    #[tokio::test]
    async fn bigtable_sends_every_mutation_with_its_condition() -> Result<()> {
        let columns = |name: Option<&str>| {
            Filter::ColumnRangeFilter(ColumnRange {
                family_name: "match".into(),
                start_qualifier: name.map(|n| StartQualifier::StartQualifierClosed(n.into())),
                end_qualifier: name.map(|n| EndQualifier::EndQualifierClosed(n.into())),
            })
        };
        let exists = [columns(None), Filter::CellsPerRowLimitFilter(1)];
        let current = [
            columns(Some("rev")),
            Filter::CellsPerColumnLimitFilter(1),
            Filter::ValueRangeFilter(ValueRange {
                start_value: Some(StartValue::StartValueClosed(b"v1".into())),
                end_value: Some(EndValue::EndValueClosed(b"v1".into())),
            }),
        ];
        for operation in MUTATIONS {
            let create = operation == "create";
            let (address, requests) = serve(vec![answer(matched(!create))]).await;
            mutate(&adapter(&address), operation, &"v1".into()).await?;
            let request = decode::<CheckAndMutateRowRequest>(&requests).remove(0);
            let Some(Filter::Chain(chain)) = request.predicate_filter.unwrap().filter else {
                panic!("{operation}: another kind of filter");
            };
            let filters = chain.filters.into_iter().map(|f| f.filter.unwrap());
            let expected: &[_] = if create { &exists } else { &current };
            assert_eq!(filters.collect::<Vec<_>>(), expected, "{operation}");
            assert_eq!(request.true_mutations.is_empty(), create, "{operation}");
            assert_eq!(request.false_mutations.is_empty(), !create, "{operation}");
        }
        Ok(())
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
                assert_eq!(requests.lock().unwrap().len(), 1, "{case}");
            }
        }
    }
    #[tokio::test]
    async fn bigtable_provider_failure_is_a_storage_error() -> Result<()> {
        for code in FAILURES.into_iter().chain(["6", "10"]) {
            let (address, requests) = serve(vec![status(code)]).await;
            always_fails(adapter(&address), &"1".into(), code).await?;
            assert_eq!(requests.lock().unwrap().len(), 4, "{code}");
        }
        let address = net::unreachable().to_string();
        always_fails(adapter(&address), &"1".into(), "unreachable").await
    }
    #[tokio::test]
    async fn bigtable_malformed_row() -> Result<()> {
        let payload = serde_json::to_vec(&sample())?;
        let (body, rev) = (("payload", &payload[..]), ("rev", &b"1"[..]));
        // One damaged byte in a name. The rest would still decode.
        let damaged = payload.iter().map(|b| if *b == b'W' { 0xff } else { *b });
        let damaged: Vec<u8> = damaged.collect();
        for (reply, expected) in [
            (answer(row(&[body], true)), "Corrupt"),
            (answer(row(&[rev], true)), "Corrupt"),
            (answer(row(&[body, ("rev", b"\xff")], true)), "Corrupt"),
            (answer(row(&[("payload", b"{"), rev], true)), "Json"),
            (answer(row(&[("payload", b"{}"), rev], true)), "Json"),
            (answer(row(&[("payload", &damaged), rev], true)), "Json"),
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
        assert_eq!(requests.lock().unwrap().len(), 0);
    }
}
