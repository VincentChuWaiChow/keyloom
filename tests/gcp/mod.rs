#![cfg(any(feature = "firestore", feature = "bigtable-emulator"))]
use super::*;
use gcloud_sdk::{
    GoogleApi, google_cloud_auth::credentials::anonymous, prost::Message, tonic::codegen::http,
};
use keyloom::Entity;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

fn unique() -> String {
    format!("test_{}", uuid::Uuid::new_v4().simple())
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Probe {
    partition: String,
    id: String,
    number: u64,
    float: f64,
    text: String,
}
fn probe(partition: &str, id: &str, size: usize) -> Probe {
    Probe {
        partition: partition.into(),
        id: id.into(),
        number: u64::MAX,
        float: 3.9285714285714293,
        text: "x".repeat(size),
    }
}
impl Entity for Probe {
    fn key(&self) -> Result<Key> {
        Key::new(&self.partition, &self.id)
    }
}
/// Every valid key must have its own record, including names that Google reserves, such as
/// `__a#b__`, and pairs that only the separator tells apart.
async fn accepts_every_key<B: Backend<Probe>>(repo: &Repository<Probe, B>) -> Result<()> {
    let long = "x".repeat(128);
    let probes = [
        (".", "."),
        ("..", ".."),
        ("__a", "b__"),
        ("__a__", "__b__"),
        ("a_b", "c"),
        ("a", "b_c"),
        ("a", "c"),
        (&long, &long),
    ]
    .map(|(partition, id)| probe(partition, id, 1));
    for probe in &probes {
        repo.create(probe).await?;
    }
    for probe in &probes {
        let row = repo.get(&probe.key()?).await?.unwrap();
        assert_eq!(&row.value, probe);
        repo.delete(&row).await?;
    }
    Ok(())
}
/// Larger than the 4 MB that gRPC clients accept by default.
async fn reads_back_a_large_record<B: Backend<Probe>>(repo: &Repository<Probe, B>) -> Result<()> {
    let large = probe("large", "record", 5 << 20);
    repo.create(&large).await?;
    let row = repo.get(&large.key()?).await?.unwrap();
    assert!(row.value == large);
    repo.delete(&row).await
}

/// An HTTP/2 GOAWAY frame with the error REFUSED_STREAM. Clients report it as UNAVAILABLE, the code
/// that retry policies usually act on. Without it they report a broken connection as UNKNOWN.
const REFUSED: &[u8] = &[0, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];

/// Forwards TCP to `upstream`. Once armed, it holds back what the server sends, answers `last_words`
/// after 500 ms and closes. Later connections work again, so a client that resends would succeed.
async fn lossy_proxy(
    upstream: &'static str,
    last_words: &'static [u8],
) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let armed = Arc::new(AtomicBool::new(false));
    let flag = armed.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let flag = flag.clone();
            tokio::spawn(async move {
                let (mut from_client, mut to_client) = client.into_split();
                let server = TcpStream::connect(upstream).await.unwrap();
                let (mut from_server, mut to_server) = server.into_split();
                let requests = tokio::io::copy(&mut from_client, &mut to_server);
                let replies = async {
                    let mut buffer = [0; 16384];
                    loop {
                        let n = from_server.read(&mut buffer).await.unwrap_or(0);
                        if flag.load(SeqCst) {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            flag.store(false, SeqCst);
                            let _ = to_client.write_all(last_words).await;
                            return;
                        }
                        if n == 0 || to_client.write_all(&buffer[..n]).await.is_err() {
                            return;
                        }
                    }
                };
                tokio::select! { _ = requests => {}, _ = replies => {} }
            });
        }
    });
    (address, armed)
}
/// Loses the answer to the next request. The connection lost before may still be closing.
async fn arm<B: Backend<Match>>(lossy: &Repository<Match, B>, k: &Key, armed: &AtomicBool) {
    for _ in 0..100 {
        if lossy.get(k).await.is_ok() {
            return armed.store(true, SeqCst);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the client did not reconnect");
}
/// The write commits and the answer is lost. The caller must see neither success nor a conflict,
/// and the write must not be sent again. A lost read must not look like a missing record.
async fn lost_answers_are_storage_errors<B: Backend<Match>>(
    direct: &Repository<Match, B>,
    lossy: &Repository<Match, B>,
    armed: &AtomicBool,
) -> Result<()> {
    let mut game = sample();
    game.match_id = unique();
    let k = game.key()?;

    arm(lossy, &k, armed).await;
    let outcome = lossy.create(&game).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    let mut row = direct.get(&k).await?.expect("the create was applied");

    arm(lossy, &k, armed).await;
    let outcome = lossy.get(&k).await.map(|row| row.is_some());
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");

    row.value.score = 7;
    arm(lossy, &k, armed).await;
    let outcome = lossy.replace(&row).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    let row = direct.get(&k).await?.unwrap();
    assert_eq!(row.value.score, 7, "the replace was applied");

    arm(lossy, &k, armed).await;
    let outcome = lossy.delete(&row).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    assert!(direct.get(&k).await?.is_none(), "the delete was applied");
    Ok(())
}

/// The gRPC status of an answer, and its messages.
type Reply = (&'static str, Vec<Vec<u8>>);
fn ok(messages: &[impl Message]) -> Reply {
    let frames = messages.iter().map(|m| {
        let mut frame = vec![0];
        frame.extend((m.encoded_len() as u32).to_be_bytes());
        frame.extend(m.encode_to_vec());
        frame
    });
    ("0", frames.collect())
}
/// A gRPC server for answers that the emulators never give. Each call gets the next reply, and the
/// last one repeats.
async fn serve(replies: Vec<Reply>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let last = replies.last().cloned();
        let mut replies = replies.into_iter().chain(last.into_iter().cycle());
        while let Some(Ok((_, mut respond))) = connection.accept().await {
            let (status, frames) = replies.next().unwrap();
            let head = http::Response::builder().header("content-type", "application/grpc");
            let mut body = respond
                .send_response(head.body(()).unwrap(), false)
                .unwrap();
            for frame in frames {
                body.send_data(frame.into(), false).unwrap();
            }
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", http::HeaderValue::from_static(status));
            body.send_trailers(trailers).unwrap();
        }
    });
    address
}

#[cfg(feature = "firestore")]
mod firestore {
    use super::*;
    use gcloud_sdk::{
        google::firestore::v1::{
            BatchGetDocumentsResponse, CommitResponse, Document, Value, WriteResult,
            batch_get_documents_response::Result::{Found, Missing},
            firestore_client::FirestoreClient,
            value::ValueType::StringValue,
        },
        prost_types::Timestamp,
    };
    use keyloom::gcp::firestore::Firestore;

    fn emulator() -> &'static str {
        local_endpoint("127.0.0.1:18082", "127.0.0.1:4588")
    }
    async fn repository<T: Entity>(address: &str, collection: &str) -> Repository<T, Firestore> {
        let database = "projects/keyloom-local/databases/(default)";
        let client = GoogleApi::from_function_with_credentials(
            FirestoreClient::new,
            format!("http://{address}"),
            Some(database.into()),
            anonymous::Builder::new().build(),
        )
        .await
        .unwrap();
        Repository::new(Firestore::new(client, database, collection))
    }
    #[tokio::test]
    #[ignore = "requires the Firestore emulator at 127.0.0.1:18082"]
    async fn firestore_contract() -> Result<()> {
        local_contract(&repository(emulator(), &unique()).await).await?;
        accepts_every_key(&repository(emulator(), &unique()).await).await?;
        // Google's emulator enforces the 1 MiB limit of Standard edition.
        if use_floci() {
            reads_back_a_large_record(&repository(emulator(), &unique()).await).await?;
        }
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires the Firestore emulator at 127.0.0.1:18082"]
    async fn firestore_lost_answers() -> Result<()> {
        let collection = unique();
        let direct = repository(emulator(), &collection).await;
        for last_words in [&[], REFUSED] {
            let (proxy, armed) = lossy_proxy(emulator(), last_words).await;
            let lossy = repository(&proxy, &collection).await;
            lost_answers_are_storage_errors(&direct, &lossy, &armed).await?;
        }
        Ok(())
    }
    /// A repository on `serve`.
    async fn answering(replies: Vec<Reply>) -> Repository<Match, Firestore> {
        repository(&serve(replies).await, "any").await
    }
    fn version(seconds: i64) -> Option<Timestamp> {
        Some(Timestamp { seconds, nanos: 0 })
    }
    /// The answer to a read of the sample with this version.
    fn found(seconds: i64) -> Reply {
        let payload = Value {
            value_type: Some(StringValue(serde_json::to_string(&sample()).unwrap())),
        };
        ok(&[BatchGetDocumentsResponse {
            result: Some(Found(Document {
                fields: [("payload".into(), payload)].into(),
                update_time: version(seconds),
                ..Default::default()
            })),
            ..Default::default()
        }])
    }
    fn missing() -> Reply {
        ok(&[BatchGetDocumentsResponse {
            result: Some(Missing("any".into())),
            ..Default::default()
        }])
    }
    fn failed(status: &'static str) -> Reply {
        (status, vec![])
    }
    /// The answer to a commit that gave the document this version.
    fn stored(update_time: Option<Timestamp>) -> Reply {
        ok(&[CommitResponse {
            write_results: vec![WriteResult {
                update_time,
                ..Default::default()
            }],
            // Not the version of the document, so the adapter must not use it.
            commit_time: version(9),
        }])
    }
    /// The outcomes of a create, and of a replace and a delete that expect version 1. Each has a
    /// server of its own. The argument of `replies` answers a read that finds the expected state.
    async fn mutations(replies: impl Fn(fn() -> Reply) -> Vec<Reply>) -> Result<[Result<()>; 3]> {
        let row = answering(vec![found(1)])
            .await
            .get(&sample().key()?)
            .await?;
        let row = row.unwrap();
        let expected = || found(1);
        Ok([
            answering(replies(missing)).await.create(&sample()).await,
            answering(replies(expected)).await.replace(&row).await,
            answering(replies(expected)).await.delete(&row).await,
        ])
    }
    /// An unavailable encryption key or a missing database gives the same codes as a stale token.
    /// After any other code but ABORTED, the commit may be stored, so it must not be sent again.
    #[tokio::test]
    async fn firestore_failure_is_not_a_conflict() -> Result<()> {
        // All codes but OK, ALREADY_EXISTS and ABORTED.
        for code in [
            "1", "2", "3", "4", "5", "7", "8", "9", "11", "12", "13", "14", "15", "16",
        ] {
            // The codes of a stale token cause a read, which fails too.
            let read = ["5", "9"].contains(&code).then(|| failed(code));
            let replies = |_: fn() -> Reply| {
                let first = [failed(code)].into_iter().chain(read.clone());
                first.chain([stored(version(2))]).collect()
            };
            for outcome in mutations(replies).await? {
                assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
            }
        }
        Ok(())
    }
    /// ABORTED ends a commit that lost to other writers. It was not stored. The adapter sends it
    /// again if the condition still holds, at most five times in total.
    #[tokio::test]
    async fn firestore_aborted_commit() -> Result<()> {
        let aborted = || failed("10");
        let stored = || stored(version(2));
        let lost = |times: usize, held: fn() -> Reply| {
            let pairs = std::iter::repeat_with(move || [aborted(), held()]);
            pairs.take(times).flatten().collect::<Vec<_>>()
        };
        for outcome in mutations(|held| [lost(4, held), vec![stored()]].concat()).await? {
            outcome?;
        }
        for outcome in mutations(|held| [lost(5, held), vec![stored()]].concat()).await? {
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        for outcome in mutations(|_| vec![aborted(), found(3), stored()]).await? {
            assert!(matches!(outcome, Err(Error::Conflict)), "{outcome:?}");
        }
        for outcome in mutations(|_| vec![aborted(), failed("14"), stored()]).await? {
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        let [_, replace, delete] = mutations(|_| vec![aborted(), missing(), stored()]).await?;
        for outcome in [replace, delete] {
            assert!(matches!(outcome, Err(Error::Conflict)), "{outcome:?}");
        }
        Ok(())
    }
    #[tokio::test]
    async fn firestore_write_without_a_version_is_a_storage_error() -> Result<()> {
        let [create, replace, delete] = mutations(|_| vec![stored(None)]).await?;
        for outcome in [create, replace] {
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        delete
    }
}

#[cfg(feature = "bigtable-emulator")]
mod bigtable {
    use super::*;
    use bigtable_rs::{
        bigtable::{BigTable, BigTableConnection},
        google::bigtable::v2::{
            ReadRowsRequest, ReadRowsResponse,
            read_rows_response::{CellChunk, cell_chunk::RowStatus},
        },
    };
    use gcloud_sdk::google::bigtable::admin::v2::{
        ColumnFamily, CreateTableRequest, DeleteTableRequest, Table,
        bigtable_table_admin_client::BigtableTableAdminClient,
    };
    use keyloom::gcp::bigtable::Bigtable;

    const EMULATOR: &str = "127.0.0.1:18086";
    const FAMILY: &str = "entity.v1";
    /// `FAMILY` as a regular expression would match this one too.
    const OTHER_FAMILY: &str = "entity-v1";

    fn client(address: &str) -> BigTable {
        let timeout = Some(Duration::from_secs(10));
        BigTableConnection::new_with_emulator(address, "keyloom-local", "local", false, 1, timeout)
            .unwrap()
            .client()
    }
    fn repository<T: Entity>(address: &str, table: &str, family: &str) -> Repository<T, Bigtable> {
        // The emulator ignores app profiles.
        Repository::new(Bigtable::new(client(address), table, family, ""))
    }
    /// Runs `check` on a new table that keeps every old cell version.
    async fn with_table(check: impl AsyncFnOnce(&str) -> Result<()>) -> Result<()> {
        let admin = GoogleApi::from_function_with_credentials(
            BigtableTableAdminClient::new,
            format!("http://{EMULATOR}"),
            None,
            anonymous::Builder::new().build(),
        )
        .await
        .map_err(Error::storage)?;
        let parent = "projects/keyloom-local/instances/local";
        let table = unique();
        let family = |name: &str| (name.to_owned(), ColumnFamily::default());
        admin
            .get()
            .create_table(CreateTableRequest {
                parent: parent.into(),
                table_id: table.clone(),
                table: Some(Table {
                    column_families: [family(FAMILY), family(OTHER_FAMILY)].into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .map_err(Error::storage)?;
        let outcome = check(&table).await;
        let name = format!("{parent}/tables/{table}");
        admin
            .get()
            .delete_table(DeleteTableRequest { name })
            .await
            .map_err(Error::storage)?;
        outcome
    }
    #[tokio::test]
    #[ignore = "requires the Bigtable emulator at 127.0.0.1:18086"]
    async fn bigtable_contract() -> Result<()> {
        with_table(async |table| {
            local_contract(&repository(EMULATOR, table, FAMILY)).await?;
            accepts_every_key(&repository(EMULATOR, table, FAMILY)).await?;
            reads_back_a_large_record(&repository(EMULATOR, table, FAMILY)).await?;
            leaves_other_families_alone(table).await
        })
        .await
    }
    /// Two entity types can share a row.
    async fn leaves_other_families_alone(table: &str) -> Result<()> {
        let repo = repository::<Match>(EMULATOR, table, FAMILY);
        let other = repository::<Match>(EMULATOR, table, OTHER_FAMILY);
        let game = sample();
        let k = game.key()?;
        other.create(&game).await?;
        assert!(repo.get(&k).await?.is_none());
        repo.create(&game).await?;
        repo.replace(&repo.get(&k).await?.unwrap()).await?;

        // One payload and one rev in each family. A replace must not leave old cells behind.
        let mut raw = client(EMULATOR);
        let request = ReadRowsRequest {
            table_name: raw.get_full_table_name(table),
            ..Default::default()
        };
        let rows = raw.read_rows(request).await.map_err(Error::storage)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.len(), 4);

        repo.delete(&repo.get(&k).await?.unwrap()).await?;
        assert_eq!(other.get(&k).await?.unwrap().value, game);
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires the Bigtable emulator at 127.0.0.1:18086"]
    async fn bigtable_lost_answers() -> Result<()> {
        with_table(async |table| {
            let direct = repository(EMULATOR, table, FAMILY);
            for last_words in [&[], REFUSED] {
                let (proxy, armed) = lossy_proxy(EMULATOR, last_words).await;
                let lossy = repository(&proxy, table, FAMILY);
                lost_answers_are_storage_errors(&direct, &lossy, &armed).await?;
            }
            Ok(())
        })
        .await
    }
    /// The service may split one row over several messages.
    #[tokio::test]
    async fn bigtable_reads_a_split_row() -> Result<()> {
        let game = sample();
        let payload = serde_json::to_vec(&game)?;
        let (start, end) = payload.split_at(10);
        let messages = [
            CellChunk {
                row_key: b"M-1042#MATCH".into(),
                family_name: Some(FAMILY.into()),
                qualifier: Some(b"payload".into()),
                value: start.into(),
                value_size: payload.len() as i32,
                ..Default::default()
            },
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
        ]
        .map(|chunk| ReadRowsResponse {
            chunks: vec![chunk],
            ..Default::default()
        });
        let address = serve(vec![ok(&messages)]).await;
        let repo = repository::<Match>(&address, "any", FAMILY);
        assert_eq!(repo.get(&game.key()?).await?.unwrap().value, game);
        Ok(())
    }
}
