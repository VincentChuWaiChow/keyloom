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

/// A gRPC server for answers that the emulators never give. Each call gets the next status, and the
/// last one repeats. Status 0 comes with the messages.
async fn serve(messages: Vec<impl Message>, statuses: &'static [&'static str]) -> String {
    let frames = messages.iter().map(|m| {
        let mut frame = vec![0];
        frame.extend((m.encoded_len() as u32).to_be_bytes());
        frame.extend(m.encode_to_vec());
        frame
    });
    let frames: Vec<_> = frames.collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let mut statuses = statuses.iter().copied();
        let mut status = "";
        while let Some(Ok((_, mut respond))) = connection.accept().await {
            status = statuses.next().unwrap_or(status);
            let head = http::Response::builder().header("content-type", "application/grpc");
            let mut body = respond
                .send_response(head.body(()).unwrap(), false)
                .unwrap();
            for frame in frames.iter().filter(|_| status == "0") {
                body.send_data(frame.clone().into(), false).unwrap();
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
            batch_get_documents_response::Result::Found, firestore_client::FirestoreClient,
            value::ValueType::StringValue,
        },
        prost_types::Timestamp,
    };
    use keyloom::{Snapshot, gcp::firestore::Firestore};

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
    async fn answering(messages: Vec<impl Message>, statuses: &'static [&'static str]) -> Repo {
        repository(&serve(messages, statuses).await, "any").await
    }
    type Repo = Repository<Match, Firestore>;
    async fn stored_row() -> Result<Snapshot<Match, Timestamp>> {
        let game = sample();
        let payload = Value {
            value_type: Some(StringValue(serde_json::to_string(&game)?)),
        };
        let found = BatchGetDocumentsResponse {
            result: Some(Found(Document {
                fields: [("payload".into(), payload)].into(),
                update_time: Some(Timestamp::default()),
                ..Default::default()
            })),
            ..Default::default()
        };
        let row = answering(vec![found], &["0"])
            .await
            .get(&game.key()?)
            .await?;
        Ok(row.unwrap())
    }
    /// An unavailable encryption key or a missing database gives the same codes as a stale token.
    #[tokio::test]
    async fn firestore_failure_is_not_a_conflict() -> Result<()> {
        let row = stored_row().await?;
        // FAILED_PRECONDITION and NOT_FOUND.
        for status in [&["9"], &["5"]] {
            let broken = answering(Vec::<Document>::new(), status).await;
            for outcome in [broken.replace(&row).await, broken.delete(&row).await] {
                assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
            }
        }
        Ok(())
    }
    /// ABORTED ends a commit that lost to other writers. It was not stored, so the adapter sends it
    /// again, at most five times in total.
    #[tokio::test]
    async fn firestore_resends_an_aborted_commit() -> Result<()> {
        let row = stored_row().await?;
        let stored = || CommitResponse {
            write_results: vec![WriteResult {
                update_time: Some(Timestamp::default()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let repo = answering(vec![stored()], &["10", "10", "10", "10", "0"]).await;
        repo.create(&row.value).await?;
        let repo = answering(vec![stored()], &["10", "6"]).await;
        let taken = repo.create(&row.value).await;
        assert!(matches!(taken, Err(Error::Conflict)), "{taken:?}");
        for operation in 0..3 {
            let repo = answering(vec![stored()], &["10", "10", "10", "10", "10", "0"]).await;
            let outcome = match operation {
                0 => repo.create(&row.value).await,
                1 => repo.replace(&row).await,
                _ => repo.delete(&row).await,
            };
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        // After any other code the commit may be stored. Here a second request would succeed.
        for statuses in &[
            ["1", "0"],
            ["2", "0"],
            ["4", "0"],
            ["8", "0"],
            ["13", "0"],
            ["14", "0"],
        ] {
            let repo = answering(vec![stored()], statuses).await;
            let outcome = repo.create(&row.value).await;
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        Ok(())
    }
    /// The commit time is not the version of the document, so it must not take its place.
    #[tokio::test]
    async fn firestore_write_without_a_version_is_a_storage_error() -> Result<()> {
        let row = stored_row().await?;
        let answer = CommitResponse {
            write_results: vec![WriteResult::default()],
            commit_time: Some(Timestamp::default()),
        };
        let repo = answering(vec![answer], &["0"]).await;
        for outcome in [repo.create(&row.value).await, repo.replace(&row).await] {
            assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
        }
        repo.delete(&row).await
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
        let address = serve(messages.into(), &["0"]).await;
        let repo = repository::<Match>(&address, "any", FAMILY);
        assert_eq!(repo.get(&game.key()?).await?.unwrap().value, game);
        Ok(())
    }
}
