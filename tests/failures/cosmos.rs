use crate::{
    Unencodable,
    model::{Match, sample},
    net,
};
use azure_core::{credentials::Secret, http::Etag};
use azure_data_cosmos::{
    AccountEndpoint, AccountReference, CosmosClient, CosmosRuntime, RoutingStrategy,
    models::ContainerProperties,
    options::{BinaryEncodingOptions, ConnectionPoolOptions},
};
use keyloom::{Backend, Entity, Error, Key, Repository, Result, Snapshot, azure::cosmos::Cosmos};
use serde_json::json;
use std::{
    collections::VecDeque,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

type Repo = Repository<Match, Cosmos>;
type Row = Option<Snapshot<Match, Etag>>;

const EMULATOR: &str = "127.0.0.1:8081";
/// The SDK default. Only an injected fault can take this long.
const PATIENT: Duration = Duration::from_secs(6);
const THROTTLED: Fault = Refused(429, "x-ms-retry-after-ms: 1");
const EMPTY_ETAG: Fault = Refused(200, "etag: ");

#[derive(Clone, Copy, Debug)]
enum Fault {
    /// Answers with this status and header and leaves the item alone.
    Refused(u16, &'static str),
    /// Executes the request and hides the result.
    Committed(Loss),
}
#[derive(Clone, Copy, Debug)]
enum Loss {
    Status(u16),
    Closed,
    Truncated,
    Stalled,
}
use Fault::{Committed, Refused};

/// A Cosmos account with one item. Each item request consumes one fault.
#[derive(Default)]
struct State {
    row: Option<Vec<u8>>,
    etag: String,
    faults: VecDeque<Fault>,
    /// One path for each item request.
    paths: Vec<String>,
    write_region: Option<SocketAddr>,
    /// Lists this account as the second write region.
    failover: bool,
}
impl State {
    fn execute(
        &mut self,
        method: &str,
        guard: &str,
        upsert: bool,
        body: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        match (method, &self.row) {
            ("GET", Some(row)) => return (200, row.clone()),
            ("POST", Some(_)) if !upsert => return (409, vec![]),
            ("GET" | "PUT" | "DELETE", None) => return (404, vec![]),
            ("PUT" | "DELETE", _) if guard != self.etag => return (412, vec![]),
            ("DELETE", _) => self.row = None,
            _ => self.row = Some(body),
        }
        self.etag = self.paths.len().to_string();
        (200, vec![])
    }
}

#[derive(Clone, Default)]
struct Account(Arc<Mutex<State>>);
impl Account {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
    async fn repo(&self, timeout: Duration) -> Repo {
        let account = self.clone();
        let addr = net::listen(move |mut socket| {
            while let Some(request) = net::read_request(&mut socket) {
                if !account.answer(request, &mut socket) {
                    return;
                }
            }
        });
        open(&connect(&addr.to_string(), http1(timeout)).await, "db").await
    }
    /// The driver prefers HTTP/2. Here the account resets the stream to lose an answer, with a code
    /// that makes the driver label the attempt "not sent".
    async fn http2_repo(&self) -> Repo {
        let account = self.clone();
        let addr = net::http2(move |request, respond| {
            let mut answer = vec![];
            if !account.answer(request, &mut answer) {
                respond.send_reset(h2::Reason::PROTOCOL_ERROR);
                return true;
            }
            let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let body = answer.split_off(end + 4);
            let head = String::from_utf8(answer).unwrap();
            let mut response = http::Response::builder().status(&head[9..12]);
            for (name, value) in head.lines().filter_map(|l| l.split_once(": ")) {
                response = response.header(name, value);
            }
            let response = response.body(()).unwrap();
            let mut stream = respond.send_response(response, false).unwrap();
            stream.send_data(io::Cursor::new(body), true).unwrap();
            true
        });
        let default = ConnectionPoolOptions::builder().build().unwrap();
        open(&connect(&addr.await, default).await, "db").await
    }
    /// Returns false to close the connection.
    fn answer(&self, request: net::Request, socket: &mut impl io::Write) -> bool {
        let header = |name| {
            let mut lines = request.head.lines().filter_map(|l| l.split_once(": "));
            lines.find(|l| l.0 == name).map_or("", |l| l.1)
        };
        let mut line = request.head.split(' ');
        let (method, path) = (line.next().unwrap(), line.next().unwrap());
        let mut state = self.state();
        let mut extra = String::new();
        let (status, body) = if path == "/" {
            let host = header("host");
            let mut writers: Vec<_> = state.write_region.iter().map(|a| a.to_string()).collect();
            if writers.is_empty() || state.failover {
                writers.push(host.into());
            }
            (200, properties(&writers, host))
        } else if path.ends_with("/colls/matches") {
            (200, CONTAINER.into())
        } else if path.ends_with("/pkranges") {
            // The driver reads this feed until it reports no change.
            extra = "etag: 1\r\n".into();
            match header("if-none-match") {
                "" => (200, RANGES.into()),
                _ => (304, vec![]),
            }
        } else {
            state.paths.push(path.into());
            let fault = state.faults.pop_front();
            if let Some(Refused(status, header)) = fault {
                extra = format!("{header}\r\n");
                (status, vec![])
            } else {
                let upsert = !header("x-ms-documentdb-is-upsert").is_empty();
                let real = state.execute(method, header("if-match"), upsert, request.body.clone());
                match fault {
                    Some(Committed(Loss::Status(status))) => (status, vec![]),
                    Some(Committed(Loss::Closed)) => return false,
                    Some(Committed(Loss::Truncated)) => {
                        let _ = socket.write_all(b"HTTP/1.1 200 X\r\ncontent-length: 1\r\n\r\n");
                        return false;
                    }
                    Some(Committed(Loss::Stalled)) => return true,
                    _ => {
                        if !state.etag.is_empty() {
                            extra = format!("etag: {}\r\n", state.etag);
                        }
                        real
                    }
                }
            }
        };
        let length = body.len();
        let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {length}\r\n{extra}\r\n");
        socket.write_all(&[head.as_bytes(), &body].concat()).is_ok()
    }
}

const CONTAINER: &str = r#"{"id":"matches","_rid":"AwAAAIIAAAA=","_self":"dbs/db/colls/matches/",
    "partitionKey":{"paths":["/pk"],"kind":"Hash","version":2}}"#;
const RANGES: &str = r#"{"_rid":"AwAAAIIAAAA=",
    "PartitionKeyRanges":[{"id":"0","minInclusive":"","maxExclusive":"FF"}]}"#;
fn properties(writers: &[String], reader: &str) -> Vec<u8> {
    let region =
        |host: &str| json!({"name": host, "databaseAccountEndpoint": format!("http://{host}/")});
    let writable: Vec<_> = writers.iter().map(|w| region(w)).collect();
    let account = json!({
        "_self": "", "id": "test", "_rid": "test",
        "writableLocations": writable, "readableLocations": [region(reader)],
        "enableMultipleWriteLocations": writers.len() > 1,
    });
    account.to_string().into()
}

fn http1(timeout: Duration) -> ConnectionPoolOptions {
    ConnectionPoolOptions::builder()
        .with_is_http2_allowed(false)
        .with_max_dataplane_request_timeout(timeout)
        .build()
        .unwrap()
}
async fn connect(addr: &str, pool: ConnectionPoolOptions) -> CosmosClient {
    assert!(
        std::env::var_os("COSMOS_DISABLE_IMDS").is_some(),
        ".cargo/config.toml sets this to stop the SDK from contacting 169.254.169.254"
    );
    let endpoint: AccountEndpoint = format!("http://{addr}").parse().unwrap();
    // Microsoft's public local emulator key.
    let key =
        "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";
    let account = AccountReference::with_authentication_key(endpoint, Secret::from(key));
    // The default runtime is global, but its connections end with the Tokio runtime of one test.
    let runtime = CosmosRuntime::builder().with_connection_pool(pool);
    CosmosClient::builder()
        .with_runtime(runtime.build().await.unwrap())
        .with_binary_encoding_options(BinaryEncodingOptions::new().with_enabled(false))
        .build(account, RoutingStrategy::PreferredRegions(vec![]))
        .await
        .unwrap()
}
async fn open(client: &CosmosClient, database: &str) -> Repo {
    let database = client.database_client(database);
    let container = database.container_client("matches", None).await;
    Repository::new(Cosmos(container.unwrap()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Write {
    Create,
    Replace,
    Delete,
}
use Write::{Create, Delete, Replace};
const WRITES: [Write; 3] = [Create, Replace, Delete];
impl Write {
    /// Stores the item that the write needs. Replacing it changes the score from 0 to 1.
    async fn prepare(self, repo: &Repo) -> Row {
        if self == Create {
            return None;
        }
        repo.create(&sample()).await.unwrap();
        let mut row = repo.get(&key()).await.unwrap().unwrap();
        row.value.score = 1;
        Some(row)
    }
    async fn run(self, repo: &Repo, row: Row) -> Result<()> {
        match self {
            Create => repo.create(&sample()).await,
            Replace => repo.replace(&row.unwrap()).await,
            Delete => repo.delete(&row.unwrap()).await,
        }
    }
    /// What a later read finds.
    fn score(self, committed: bool) -> Option<u32> {
        match self {
            Create => committed.then_some(0),
            Replace => Some(u32::from(committed)),
            Delete => (!committed).then_some(0),
        }
    }
}
fn key() -> Key {
    sample().key().unwrap()
}
async fn score(repo: &Repo) -> Result<Option<u32>> {
    Ok(repo.get(&key()).await?.map(|row| row.value.score))
}

/// Runs one write against an account without other items. At least one fault must occur.
async fn attempt(account: &Account, repo: &Repo, write: Write, faults: &[Fault]) -> Result<()> {
    account.state().row = None;
    let row = write.prepare(repo).await;
    account.state().faults = faults.iter().copied().collect();
    let result = write.run(repo, row).await;
    let left = std::mem::take(&mut account.state().faults).len();
    assert!(left < faults.len(), "{write:?} {faults:?}: no fault");
    result
}

#[tokio::test]
async fn own_commit_is_not_a_conflict() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    for loss in [
        Loss::Closed,
        Loss::Truncated,
        Loss::Status(408),
        Loss::Status(500),
        Loss::Status(503),
    ] {
        for faults in [
            vec![Committed(loss)],
            vec![Committed(loss), THROTTLED],
            vec![THROTTLED, Committed(loss)],
        ] {
            for write in WRITES {
                let result = attempt(&account, &repo, write, &faults).await;
                let case = format!("{write:?} {faults:?}: {result:?}");
                assert!(matches!(result, Err(Error::Storage(_))), "{case}");
                assert_eq!(score(&repo).await?, write.score(true), "{case}");
            }
        }
    }
    Ok(())
}

/// A read after the write could return the version of another client's write.
#[tokio::test]
async fn write_takes_its_version_from_the_answer() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    let mut item = repo.first_or_new(sample()).await?;
    repo.save(&mut item).await?;
    repo.save(&mut item).await?;
    assert_eq!(account.state().paths.len(), 3, "a read and two writes");
    Ok(())
}

/// The rejected resend must not start another round, which would apply the change again.
#[tokio::test]
async fn lost_answer_ends_an_update_or_create() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    for write in [Create, Replace] {
        account.state().row = None;
        write.prepare(&repo).await;
        // The change runs between the read and the write, so the fault hits the write.
        let change = |m: &mut Match| {
            m.score += 1;
            account.state().faults = [Committed(Loss::Closed)].into();
        };
        let result = repo.update_or_create(sample(), change).await.map(drop);
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
        assert!(account.state().faults.is_empty());
        assert_eq!(score(&repo).await?, Some(1), "{write:?}");
    }
    Ok(())
}

/// The write is stored, so a conflict would be wrong. Nobody can use the record without a reload.
#[tokio::test]
async fn stored_write_without_an_etag_is_a_storage_error() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    for write in [Create, Replace] {
        let bare = Committed(Loss::Status(200));
        let result = attempt(&account, &repo, write, &[bare]).await;
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
        assert_eq!(score(&repo).await?, write.score(true));
        // The scripted account stores nothing here, but its answer reports success.
        let result = attempt(&account, &repo, write, &[EMPTY_ETAG]).await;
        assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    }
    Ok(())
}

#[tokio::test]
async fn own_commit_before_a_stream_reset_is_not_a_conflict() -> Result<()> {
    let account = Account::default();
    let repo = account.http2_repo().await;
    for write in WRITES {
        let result = attempt(&account, &repo, write, &[Committed(Loss::Closed)]).await;
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{write:?}: {result:?}"
        );
        assert_eq!(score(&repo).await?, write.score(true), "{write:?}");
    }
    Ok(())
}

#[tokio::test]
async fn own_commit_before_a_timeout_is_not_a_conflict() -> Result<()> {
    let account = Account::default();
    let hasty = account.repo(Duration::from_millis(500)).await;
    let result = attempt(&account, &hasty, Create, &[Committed(Loss::Stalled)]).await;
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    let repo = account.repo(PATIENT).await;
    assert_eq!(score(&repo).await?, Create.score(true));
    Ok(())
}

#[tokio::test]
async fn rejected_condition_is_a_conflict_even_after_a_refused_attempt() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    for (write, rejection) in [
        (Create, Refused(409, "")),
        (Replace, Refused(412, "")),
        (Replace, Refused(404, "")),
        (Delete, Refused(412, "")),
        (Delete, Refused(404, "x-ms-substatus: 0")),
    ] {
        for faults in [
            vec![rejection],
            vec![THROTTLED, Refused(449, ""), rejection],
        ] {
            let result = attempt(&account, &repo, write, &faults).await;
            let case = format!("{write:?} {faults:?}: {result:?}");
            assert!(matches!(result, Err(Error::Conflict)), "{case}");
            assert_eq!(score(&repo).await?, write.score(false), "{case}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn refused_write_is_a_storage_error() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    for refusal in [
        Refused(400, ""),
        // The number that the SDK gives an error of its own encoder.
        Refused(400, "x-ms-substatus: 20021"),
        Refused(401, ""),
        Refused(403, ""),
        Refused(404, "x-ms-substatus: 1002"),
        Refused(404, "x-ms-substatus: 1003"),
        Refused(413, ""),
        THROTTLED,
        Refused(500, ""),
        Refused(503, ""),
    ] {
        for write in WRITES {
            let result = attempt(&account, &repo, write, &[refusal; 32]).await;
            let case = format!("{write:?} {refusal:?}: {result:?}");
            assert!(matches!(result, Err(Error::Storage(_))), "{case}");
            assert_eq!(score(&repo).await?, write.score(false), "{case}");
        }
    }
    // A create has no version that could conflict with a missing resource.
    let result = attempt(&account, &repo, Create, &[Refused(404, "")]).await;
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn failed_read_is_not_absence() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    repo.create(&sample()).await?;
    for fault in [
        Committed(Loss::Closed),
        Committed(Loss::Truncated),
        Refused(401, ""),
        Refused(403, ""),
        Refused(404, "x-ms-substatus: 1002"),
        Refused(408, ""),
        THROTTLED,
        Refused(500, ""),
        Refused(503, ""),
    ] {
        account.state().faults = [fault; 32].into();
        let result = score(&repo).await;
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{fault:?}: {result:?}"
        );
        let left = std::mem::take(&mut account.state().faults).len();
        assert!(left < 32, "{fault:?}: no fault");
    }
    Ok(())
}

#[tokio::test]
async fn malformed_row_is_an_error() {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    let row = |payload| json!({"pk": "M-1042", "id": "MATCH", "payload": payload}).to_string();
    let mut other = sample();
    other.match_id.push('x');
    let storage: fn(&Error) -> bool = |e| matches!(e, Error::Storage(_));
    for (case, etag, body, expected) in [
        (
            "no payload",
            "1",
            r#"{"pk":"M-1042","id":"MATCH"}"#.into(),
            storage,
        ),
        ("payload of another type", "1", row(json!("text")), storage),
        ("malformed JSON", "1", "{".into(), storage),
        ("empty body", "1", String::new(), storage),
        ("no etag", "", row(json!(sample())), |e| {
            matches!(e, Error::Corrupt)
        }),
        ("another key", "1", row(json!(other)), |e| {
            matches!(e, Error::KeyMismatch)
        }),
    ] {
        account.state().row = Some(body.into());
        account.state().etag = etag.into();
        let result = score(&repo).await;
        assert!(result.as_ref().is_err_and(expected), "{case}: {result:?}");
    }
    account.state().faults = [EMPTY_ETAG].into();
    let result = score(&repo).await;
    assert!(matches!(result, Err(Error::Corrupt)), "{result:?}");
}

/// The URL path of the SDK would lose `.` and `..`.
#[tokio::test]
async fn dot_ids_address_an_item() -> Result<()> {
    let account = Account::default();
    let repo = account.repo(PATIENT).await;
    let db = repo.backend();
    for id in [".", ".."] {
        let key = Key::new("M-1042", id)?;
        // A stored format. Changing it is a data migration.
        let name = format!("~{id}");
        let assert_stored_name = || {
            let row = account.state().row.clone().unwrap();
            let row: serde_json::Value = serde_json::from_slice(&row).unwrap();
            assert_eq!(row["id"], name);
        };
        db.write(&key, &sample(), None).await?;
        assert_stored_name();
        let (_, v): (Match, _) = db.read(&key).await?.unwrap();
        db.write(&key, &sample(), Some(&v)).await?;
        assert_stored_name();
        let (_, v): (Match, _) = db.read(&key).await?.unwrap();
        Backend::<Match>::remove(db, &key, &v).await?;
        assert!(account.state().row.is_none());
        let items = "/dbs/db/colls/matches/docs";
        let item = format!("{items}/{name}");
        let paths = std::mem::take(&mut account.state().paths);
        assert_eq!(paths, [items, &item, &item, &item, &item]);
    }
    Ok(())
}

#[tokio::test]
async fn value_that_cannot_be_encoded_is_not_sent() {
    let account = Account::default();
    let repo = Repository::new(Cosmos(account.repo(PATIENT).await.backend().0.clone()));
    let result = repo.create(&Unencodable::new()).await;
    assert!(
        matches!(result, Err(Error::Unstorable { .. })),
        "{result:?}"
    );
    assert!(account.state().paths.is_empty());
}

#[tokio::test]
async fn unreachable_write_region_is_a_storage_error() -> Result<()> {
    let account = Account::default();
    account.state().write_region = Some(net::unreachable());
    let repo = account.repo(PATIENT).await;
    let result = repo.create(&sample()).await;
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    assert_eq!(score(&repo).await?, None);
    Ok(())
}

/// The driver labels this attempt "not sent". A stream reset after a commit has the same label.
#[tokio::test]
async fn rejection_after_a_refused_connection_is_a_storage_error() -> Result<()> {
    let account = Account::default();
    account.state().write_region = Some(net::unreachable());
    account.state().failover = true;
    account.state().row = Some(vec![]);
    let result = account.repo(PATIENT).await.create(&sample()).await;
    assert!(matches!(result, Err(Error::Storage(_))), "{result:?}");
    assert_eq!(account.state().paths.len(), 1);
    Ok(())
}

async fn emulator_database(client: &CosmosClient) -> String {
    let name = format!("ep{}", uuid::Uuid::new_v4().simple());
    client.create_database(&name, None).await.unwrap();
    let container = ContainerProperties::new("matches", "/pk".into());
    let database = client.database_client(&name);
    database.create_container(container, None).await.unwrap();
    name
}

#[tokio::test]
#[ignore = "requires Azure Cosmos DB Linux emulator vNext at localhost:8081"]
async fn emulator_commit_with_lost_response_is_found_by_a_fresh_read() -> Result<()> {
    let client = connect(EMULATOR, http1(PATIENT)).await;
    for (write, request) in [(Create, "POST /"), (Replace, "PUT /"), (Delete, "DELETE /")] {
        let database = emulator_database(&client).await;
        let proxy = net::Proxy::new(EMULATOR);
        let repo = open(
            &connect(&proxy.addr.to_string(), http1(PATIENT)).await,
            &database,
        )
        .await;
        let row = write.prepare(&repo).await;
        proxy.lose(request);
        let result = write.run(&repo, row).await;
        let found = score(&open(&client, &database).await).await;
        client
            .database_client(&database)
            .delete(None)
            .await
            .unwrap();
        assert_eq!(proxy.lost(), 1, "{write:?}");
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{write:?}: {result:?}"
        );
        assert_eq!(found?, write.score(true), "{write:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires Azure Cosmos DB Linux emulator vNext at localhost:8081"]
async fn emulator_without_the_container_is_not_a_conflict() -> Result<()> {
    let client = connect(EMULATOR, http1(PATIENT)).await;
    let database = emulator_database(&client).await;
    let repo = open(&client, &database).await;
    let rows = [None, Replace.prepare(&repo).await, repo.get(&key()).await?];
    repo.backend().0.delete(None).await.unwrap();
    let mut results = vec![];
    for (write, row) in WRITES.into_iter().zip(rows) {
        results.push((write, write.run(&repo, row).await));
    }
    client
        .database_client(&database)
        .delete(None)
        .await
        .unwrap();
    for (write, result) in results {
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{write:?}: {result:?}"
        );
    }
    Ok(())
}
