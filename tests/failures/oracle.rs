use crate::{
    Unencodable,
    model::{Match, sample},
    net,
};
use keyloom::{Backend, Entity, Error, Repository, Result, oracle::nosql::OracleNosql};
use oracle_nosql_rust_sdk::{
    Handle, HandleBuilder, HandleMode, NoSQLError, NoSQLErrorCode as Code, TableRequest,
};
use std::{
    io::Read,
    net::SocketAddr,
    sync::{Arc, Mutex},
    thread::{self, ThreadId},
    time::Duration,
};

const ENGINE: &str = "127.0.0.1:18081";
const PATIENT: Duration = Duration::from_secs(20);

// Op codes in the request header.
const DELETE_IF_VERSION: u8 = 1;
const GET: u8 = 2;
const PUT_IF_ABSENT: u8 = 4;
const PUT_IF_VERSION: u8 = 6;
const MUTATIONS: [u8; 3] = [PUT_IF_ABSENT, PUT_IF_VERSION, DELETE_IF_VERSION];

// The SDK speaks binary NSON. Each value starts with a type code.
fn packed(n: usize) -> Vec<u8> {
    match n {
        0..=120 => vec![n as u8 + 127],
        _ => vec![0xf8, u8::try_from(n - 121).unwrap()],
    }
}
fn binary(b: &[u8]) -> Vec<u8> {
    [vec![1], packed(b.len()), b.into()].concat()
}
fn boolean(b: bool) -> Vec<u8> {
    vec![2, b.into()]
}
fn int(n: usize) -> Vec<u8> {
    [vec![4], packed(n)].concat()
}
fn map(fields: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut items = (fields.len() as u32).to_be_bytes().to_vec();
    for (name, value) in fields {
        items.extend([&text(name)[1..], value].concat());
    }
    [&[6][..], &(items.len() as u32).to_be_bytes(), &items].concat()
}
fn text(s: &str) -> Vec<u8> {
    [vec![7], packed(s.len()), s.into()].concat()
}
const NULL: u8 = 11;

type Reply = Option<(u16, Vec<u8>)>;
/// A reply without an error, like the ones captured from the real HTTP proxy.
fn ok(fields: &[(&str, Vec<u8>)]) -> Reply {
    Some((200, map(&[&[("e", int(0))], fields].concat())))
}
fn error(code: Code, message: &str) -> Reply {
    let fields = [("e", int(code as usize)), ("x", text(message))];
    Some((200, map(&fields)))
}
fn stored() -> Reply {
    let payload = text(&serde_json::to_string(&sample()).unwrap());
    let row = [("rv", binary(b"v1")), ("l", map(&[("payload", payload)]))];
    ok(&[("r", map(&row))])
}

fn has(request: &[u8], name: &str, value: Vec<u8>) -> bool {
    let field = [&text(name)[1..], &value].concat();
    request.windows(field.len()).any(|w| w == field)
}

/// Received op codes. `net::http` runs the handler on the thread of the connection.
type Seen = Arc<Mutex<Vec<(u8, ThreadId)>>>;
fn serve(reply: impl Fn(u8) -> Reply + Send + 'static) -> (SocketAddr, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let addr = net::http(move |request| {
        let field = request.body.windows(4).find(|w| w[..3] == [128, b'o', 4]);
        let op = field.unwrap()[3] - 127;
        for (column, value) in [("pk", "M-1042"), ("id", "MATCH")] {
            assert!(has(&request.body, column, text(value)), "{column}");
        }
        // Consistency type 0 is Absolute.
        let absolute = has(&request.body, "co", map(&[("y", int(0))]));
        assert_eq!(absolute, op == GET);
        log.lock().unwrap().push((op, thread::current().id()));
        reply(op)
    });
    (addr, seen)
}
fn ops(seen: &Seen) -> Vec<u8> {
    seen.lock().unwrap().iter().map(|(op, _)| *op).collect()
}

async fn handle(addr: SocketAddr, timeout: Duration) -> Result<Handle> {
    HandleBuilder::new()
        .mode(HandleMode::Onprem)
        .and_then(|b| b.endpoint(&format!("http://{addr}")))
        .and_then(|b| b.timeout(timeout))
        .map_err(Error::storage)?
        .build()
        .await
        .map_err(Error::storage)
}
async fn connect(addr: SocketAddr, timeout: Duration) -> Result<OracleNosql> {
    Ok(OracleNosql::new(handle(addr, timeout).await?, "Matches"))
}

/// One request of each kind, in the order GET, then `MUTATIONS`.
async fn every_operation(db: &OracleNosql) -> Result<[(&'static str, Result<()>); 4]> {
    let (value, version) = (sample(), b"v1".to_vec());
    let key = value.key()?;
    let read: Result<Option<(Match, _)>> = db.read(&key).await;
    Ok([
        ("read", read.map(|_| ())),
        ("create", db.write(&key, &value, None).await.map(drop)),
        (
            "replace",
            db.write(&key, &value, Some(&version)).await.map(drop),
        ),
        ("delete", Backend::<Match>::remove(db, &key, &version).await),
    ])
}

/// The mutation always follows a read, so it reuses the connection of that read.
async fn mutate(repo: &Repository<Match, OracleNosql>, op: u8, arm: impl FnOnce()) -> Result<()> {
    let found = repo.get(&sample().key()?).await?;
    arm();
    match (op, found) {
        (PUT_IF_ABSENT, _) => repo.create(&sample()).await,
        (PUT_IF_VERSION, Some(mut item)) => {
            item.value.score += 1;
            repo.replace(&item).await
        }
        (_, item) => repo.delete(&item.unwrap()).await,
    }
}

fn assert_storage(case: &str, result: Result<()>, code: Code) {
    let Err(Error::Storage(source)) = &result else {
        panic!("{case}: {result:?}")
    };
    let source = source.downcast_ref::<NoSQLError>().unwrap();
    assert_eq!(source.code, code, "{case}: {source}");
}

#[tokio::test]
async fn failed_request_is_a_storage_error() -> Result<()> {
    let success = [("rv", binary(b"v2")), ("ss", boolean(true))];
    let mut truncated = ok(&success).unwrap().1;
    truncated.pop();
    for (case, reply, code) in [
        ("connection closed", None, Code::ServerError),
        ("empty", Some((200, vec![])), Code::BadProtocolMessage),
        (
            "truncated",
            Some((200, truncated)),
            Code::BadProtocolMessage,
        ),
        ("HTML", Some((200, b"<p>".into())), Code::BadProtocolMessage),
        ("500", Some((500, vec![])), Code::IllegalArgument),
        ("503", Some((503, vec![])), Code::IllegalArgument),
        (
            "no table",
            error(Code::TableNotFound, "x"),
            Code::TableNotFound,
        ),
        (
            "denied",
            error(Code::InsufficientPermission, "x"),
            Code::InsufficientPermission,
        ),
        (
            "timeout",
            error(Code::RequestTimeout, "x"),
            Code::RequestTimeout,
        ),
    ] {
        let (addr, seen) = serve(move |_| reply.clone());
        for (name, result) in every_operation(&connect(addr, PATIENT).await?).await? {
            assert_storage(&format!("{case}, {name}"), result, code);
        }
        assert_eq!(ops(&seen)[..1], [GET], "{case}");
        assert_eq!(ops(&seen)[1..], MUTATIONS, "{case}");
    }
    Ok(())
}

#[tokio::test]
async fn unreachable_or_silent_server_is_a_storage_error() -> Result<()> {
    let silent = net::listen(|mut socket| {
        let _ = socket.read_to_end(&mut Vec::new());
    });
    let brief = Duration::from_millis(40);
    for (case, addr, timeout, code) in [
        (
            "unreachable",
            net::unreachable(),
            PATIENT,
            Code::ServerError,
        ),
        ("silent", silent, brief, Code::RequestTimeout),
    ] {
        for (name, result) in every_operation(&connect(addr, timeout).await?).await? {
            assert_storage(&format!("{case}, {name}"), result, code);
        }
    }
    Ok(())
}

#[tokio::test]
async fn mutation_is_sent_only_once() -> Result<()> {
    for (case, reply, code) in [
        ("lost response", None, Code::ServerError),
        // The SDK repeats a read for up to 40 times after this reply.
        (
            "retryable",
            error(Code::SecurityInfoUnavailable, "NotAuthenticated. "),
            Code::SecurityInfoUnavailable,
        ),
    ] {
        for op in MUTATIONS {
            let reply = reply.clone();
            let (addr, seen) = serve(move |op| if op == GET { stored() } else { reply.clone() });
            let repo = Repository::new(connect(addr, PATIENT).await?);
            let result = mutate(&repo, op, || ()).await;
            assert_storage(&format!("{case}, op {op}"), result, code);
            assert_eq!(ops(&seen), [GET, op], "{case}");
            let seen = seen.lock().unwrap();
            assert_eq!(seen[0].1, seen[1].1, "{case}, op {op}: new connection");
        }
    }
    Ok(())
}

#[tokio::test]
async fn only_an_unmet_condition_is_a_conflict() -> Result<()> {
    let rejected = ("ss", boolean(false));
    let existing = ("ri", map(&[("ev", binary(b"v2"))]));
    let met = vec![("rv", binary(b"v2")), ("ss", boolean(true))];
    for (case, fields, conflict) in [
        ("met", met, false),
        ("other version", vec![rejected.clone(), existing], true),
        ("no row", vec![rejected], true),
    ] {
        let (addr, _) = serve(move |_| ok(&fields));
        let [read, mutations @ ..] = every_operation(&connect(addr, PATIENT).await?).await?;
        assert!(read.1.is_ok(), "{case}: {read:?}");
        for (name, result) in mutations {
            match (result, conflict) {
                (Ok(()), false) | (Err(Error::Conflict), true) => {}
                (result, _) => panic!("{case}, {name}: {result:?}"),
            }
        }
    }
    Ok(())
}

/// A read after the write could return the version of another client's write.
#[tokio::test]
async fn write_takes_its_version_from_the_answer() -> Result<()> {
    let (addr, seen) = serve(|_| ok(&[("rv", binary(b"v2")), ("ss", boolean(true))]));
    let db = connect(addr, PATIENT).await?;
    let old = b"v1".to_vec();
    for expected in [None, Some(&old)] {
        let new = db.write(&sample().key()?, &sample(), expected).await?;
        assert_eq!(new, b"v2");
    }
    assert_eq!(ops(&seen), [PUT_IF_ABSENT, PUT_IF_VERSION]);
    Ok(())
}

/// The SDK would send the next put or delete with an empty version unconditionally.
#[tokio::test]
async fn stored_write_with_an_empty_version_is_a_storage_error() -> Result<()> {
    let (addr, _) = serve(|_| ok(&[("rv", binary(b"")), ("ss", boolean(true))]));
    let [_, create, replace, delete] = every_operation(&connect(addr, PATIENT).await?).await?;
    for (name, result) in [create, replace] {
        assert!(
            matches!(result, Err(Error::Storage(_))),
            "{name}: {result:?}"
        );
    }
    delete.1
}

#[tokio::test]
async fn unreadable_row_is_neither_absent_nor_a_snapshot() -> Result<()> {
    let version = || ("rv", binary(b"v1"));
    let payload = |value| ("l", map(&[("payload", value)]));
    let good = || payload(text(&serde_json::to_string(&sample()).unwrap()));
    for (case, row, json) in [
        ("no payload", vec![version(), ("l", map(&[]))], false),
        ("null payload", vec![version(), payload(vec![NULL])], false),
        ("integer payload", vec![version(), payload(int(1))], false),
        ("malformed JSON", vec![version(), payload(text("{"))], true),
        ("other JSON", vec![version(), payload(text("{}"))], true),
        ("no version", vec![good()], false),
        // The SDK would send an unconditional put or delete for this snapshot.
        ("empty version", vec![("rv", binary(b"")), good()], false),
        ("no value", vec![version()], false),
    ] {
        let (addr, _) = serve(move |_| ok(&[("r", map(&row))]));
        let repo = Repository::<Match, _>::new(connect(addr, PATIENT).await?);
        match (repo.get(&sample().key()?).await, json) {
            (Err(Error::Corrupt), false) | (Err(Error::Json(_)), true) => {}
            (result, _) => panic!("{case}: {:?}", result.map(|r| r.map(|r| r.value))),
        }
    }
    Ok(())
}

#[tokio::test]
async fn value_that_cannot_be_encoded_is_not_sent() -> Result<()> {
    let (addr, seen) = serve(|_| None);
    let repo = Repository::new(connect(addr, PATIENT).await?);
    let result = repo.create(&Unencodable::new()).await;
    assert!(
        matches!(result, Err(Error::Unstorable { .. })),
        "{result:?}"
    );
    assert!(ops(&seen).is_empty());
    Ok(())
}

async fn ddl(handle: &Handle, table: &str, statement: &str) -> Result<()> {
    TableRequest::new(table)
        .statement(statement)
        .execute(handle)
        .await
        .map_err(Error::storage)?
        .wait_for_completion_ms(handle, 30000, 100)
        .await
        .map_err(Error::storage)?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires local Oracle NoSQL HTTP proxy at 127.0.0.1:18081"]
async fn lost_response_hides_a_committed_mutation() -> Result<()> {
    let table = format!("ep{}", uuid::Uuid::new_v4().simple());
    let engine = handle(ENGINE.parse().unwrap(), PATIENT).await?;
    let healthy = Repository::<Match, _>::new(OracleNosql::new(engine.clone(), &table));
    let columns = "pk STRING, id STRING, payload STRING, PRIMARY KEY (SHARD(pk), id)";
    let create = format!("CREATE TABLE {table} ({columns})");
    ddl(&engine, &table, &create).await?;
    let outcomes = async {
        let mut outcomes = Vec::new();
        for op in MUTATIONS {
            let proxy = net::Proxy::new(ENGINE);
            let lossy = handle(proxy.addr, PATIENT).await?;
            let repo = Repository::new(OracleNosql::new(lossy, &table));
            let result = mutate(&repo, op, || proxy.lose(&sample().match_id)).await;
            let committed = healthy.get(&sample().key()?).await?;
            outcomes.push((op, result, proxy.lost(), committed.map(|r| r.value.score)));
        }
        Ok::<_, Error>(outcomes)
    }
    .await;
    ddl(&engine, &table, &format!("DROP TABLE {table}")).await?;
    for ((op, result, lost, committed), expected) in
        outcomes?.into_iter().zip([Some(0), Some(1), None])
    {
        assert_eq!(lost, 1, "op {op}");
        assert_storage(&format!("op {op}"), result, Code::ServerError);
        assert_eq!(committed, expected, "op {op}");
    }
    Ok(())
}
