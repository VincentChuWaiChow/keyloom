//! KL-15 in memory. `tests/contract.rs` opens an entity on each local database.
#[path = "../examples/tournament/model.rs"]
#[allow(dead_code)]
mod model;
#[allow(dead_code)]
mod support;

use keyloom::{
    Backend, Connect, Database, DynBackend, DynRepository, Entity, Error, Key, Limits, Mapped,
    Memory, MongoDb, NamedConnection, Repository, Result, Service, TableNames, aws, azure, gcp,
    mapping::MemoryTables, oracle,
};
use model::{Match, sample};
use serde::{Deserialize, Serialize};
use support::local_contract;

fn memory(tables: TableNames) -> Database<Memory> {
    Database::new(MemoryTables::default(), tables)
}

/// A second AWS account.
enum Reporting {}
impl NamedConnection for Reporting {
    const ID: &'static str = "aws/reporting";
    type Service = aws::DynamoDb;
}

/// Another set of tables in memory.
enum Second {}
impl NamedConnection for Second {
    const ID: &'static str = "example/second";
    type Service = Memory;
}

macro_rules! on {
    ($($entity:ident $service:ty,)*) => {$(
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        struct $entity {
            id: String,
            count: u64,
            ratio: f64,
            note: String,
        }
        impl $entity {
            fn new(id: &str) -> Self {
                Self { id: id.into(), count: 0, ratio: 0.5, note: String::new() }
            }
        }
        impl Entity for $entity {
            fn key(&self) -> Result<Key> {
                Key::new("P", &self.id)
            }
        }
        impl Mapped for $entity {
            const TABLE: &'static str = "shared";
            type Service = $service;
        }
    )*};
}
on! {
    OnDynamo aws::DynamoDb,
    OnCosmos azure::CosmosNoSql,
    OnFirestore gcp::FirestoreNative,
    OnBigtable gcp::CloudBigtable,
    OnOracle oracle::NosqlDatabase,
    OnMongo MongoDb,
    OnReporting Reporting,
    OnMemory Memory,
    OnShelf Shelf,
}

#[test]
fn each_service_has_the_name_rule_of_its_provider() {
    fn check<S: Service>(good: &[&str], bad: &[&str]) {
        for name in good {
            assert_eq!(S::check_table(name), Ok(()), "{} {name:?}", S::ID);
        }
        for name in bad {
            assert!(S::check_table(name).is_err(), "{} {name:?}", S::ID);
        }
    }
    let x = |n: usize| "x".repeat(n);
    let umlauts = "ü".repeat(255);
    check::<aws::DynamoDb>(
        &["a_B-1.c", "abc", &x(255)],
        &["", "ab", &x(256), "a b", "a/b", "tür"],
    );
    check::<Reporting>(&["abc"], &["ab"]);
    check::<aws::DynamoDbTyped>(&["abc"], &["ab"]);
    check::<azure::CosmosNoSql>(
        &["a", "a b", " a", "a%62", "...", &umlauts],
        &[
            "",
            &x(256),
            "a/b",
            "a\\b",
            "a?",
            "a#",
            ".",
            "..",
            "a ",
            "a\tb",
            "\na",
            "a\r",
            "a\u{1}b",
            "a\u{7f}b",
            "a\u{85}b",
        ],
    );
    check::<gcp::FirestoreNative>(
        &["a", "a.b", "__ab", "ab__", "___", "tür", &x(1500)],
        &[
            "",
            ".",
            "..",
            "a/b",
            "__a__",
            "____",
            &x(1501),
            &"ü".repeat(751),
        ],
    );
    check::<gcp::CloudBigtable>(
        &["_a-b.c", "1", &x(50)],
        &["", "-a", ".a", "a b", "tür", &x(51)],
    );
    check::<oracle::NosqlDatabase>(
        &["a", "A_1", &x(256)],
        &["", "_a", "1a", "a-b", "a.b", "tür", &x(257)],
    );
    check::<MongoDb>(
        &["a", "a.b", "a b", "systems", &x(253)],
        &[
            "",
            "a$b",
            "a\0b",
            ".a",
            "system.a",
            "a.system.b",
            &x(254),
            &"ü".repeat(127),
        ],
    );
    check::<Memory>(&["a"], &[""]);
    // The advice in the documents: this fits everywhere.
    let portable = format!("a_{}", x(48));
    check::<aws::DynamoDb>(&[&portable], &[]);
    check::<azure::CosmosNoSql>(&[&portable], &[]);
    check::<gcp::FirestoreNative>(&[&portable], &[]);
    check::<gcp::CloudBigtable>(&[&portable], &[]);
    check::<oracle::NosqlDatabase>(&[&portable], &[]);
    check::<MongoDb>(&[&portable], &[]);
}

#[test]
fn no_index_attributes_without_a_declaration() -> Result<()> {
    assert_eq!(OnDynamo::new("id").index_attributes()?, []);
    Ok(())
}

#[test]
fn an_id_never_changes() {
    // Applications compare their configuration with it.
    let ids = [
        aws::DynamoDb::ID,
        aws::DynamoDbTyped::ID,
        azure::CosmosNoSql::ID,
        gcp::FirestoreNative::ID,
        gcp::CloudBigtable::ID,
        oracle::NosqlDatabase::ID,
        MongoDb::ID,
        Memory::ID,
    ];
    let documented = [
        "aws/dynamodb",
        "aws/dynamodb-typed",
        "azure/cosmos-nosql",
        "gcp/firestore",
        "gcp/bigtable",
        "oracle/nosql",
        "mongodb",
        "memory",
    ];
    assert_eq!(ids, documented);
}

#[test]
fn an_environment_names_its_tables() -> Result<()> {
    let plain = memory(TableNames::as_declared());
    assert_eq!(plain.table_name::<OnDynamo>()?, "shared");
    let staging = memory(TableNames::affixed("staging_", "_v2").exact::<OnDynamo>("Legacy"));
    assert_eq!(staging.table_name::<Match>()?, "staging_matches_v2");
    // The exact name belongs to the table, so it counts for every entity in it.
    assert_eq!(staging.table_name::<OnDynamo>()?, "Legacy");
    assert_eq!(staging.table_name::<OnMongo>()?, "Legacy");
    // A shared default can be replaced for one environment.
    let twice = TableNames::as_declared().exact::<OnDynamo>("a");
    let twice = memory(twice.exact::<OnDynamo>("b_2"));
    assert_eq!(twice.table_name::<OnDynamo>()?, "b_2");
    Ok(())
}

fn refused<T>(outcome: Result<T>) -> String {
    let error = outcome.err().expect("the name must be refused");
    assert!(matches!(error, Error::InvalidTable { .. }), "{error}");
    error.to_string()
}
#[tokio::test]
async fn a_bad_name_is_refused_when_the_entity_is_opened() -> Result<()> {
    // An environment can be what breaks a name. In memory, the declared service has the rule.
    let dashed = memory(TableNames::affixed("eu-west-", ""));
    let message = "oracle/nosql does not accept the table name \"eu-west-shared\": \
                   a letter, then up to 255 letters, digits or _";
    assert_eq!(refused(dashed.table_name::<OnOracle>()), message);
    assert_eq!(refused(dashed.repository_here::<OnOracle>().await), message);
    assert_eq!(refused(dashed.repository_dyn::<OnOracle>().await), message);
    dashed.repository_here::<OnMongo>().await?;
    let spaced = memory(TableNames::affixed("eu west ", ""));
    let message = refused(spaced.repository_here::<OnReporting>().await);
    assert!(message.starts_with("aws/reporting does not accept"));
    spaced.repository::<OnMemory>().await?;
    let trailing = memory(TableNames::affixed("", " "));
    let message = "azure/cosmos-nosql does not accept the table name \"shared \": \
                   1 to 255 characters without / \\ ? # or control characters, \
                   not . or .., and no space at the end";
    assert_eq!(refused(trailing.table_name::<OnCosmos>()), message);
    let hidden = memory(TableNames::affixed(".", ""));
    let message = "mongodb does not accept the table name \".shared\": \
                   1 to 253 bytes without $ or NUL, no . at the start, and no system. part";
    assert_eq!(refused(hidden.table_name::<OnMongo>()), message);

    // A connection of its own has the same rules, and the message names it.
    let empty = || TableNames::as_declared().exact::<OnDynamo>("");
    let second = Database::<Second>::new(MemoryTables::default(), empty());
    let message = refused(second.repository_here::<OnMemory>().await);
    assert!(message.starts_with("example/second does not"), "{message}");
    // The entity brings the rule of its service into memory here too.
    let message = refused(second.repository_here::<OnOracle>().await);
    assert!(message.starts_with("oracle/nosql does not"), "{message}");
    Ok(())
}

#[tokio::test]
async fn memory_has_the_limits_of_the_declared_service() -> Result<()> {
    macro_rules! outcome {
        ($entity:ident, $change:expr) => {{
            let db = memory(TableNames::as_declared());
            let repo = db.repository_here::<$entity>().await?;
            let mut one = $entity::new("id");
            let change: fn(&mut $entity) = $change;
            change(&mut one);
            match repo.create(&one).await {
                Ok(()) => {
                    assert_eq!(repo.get(&one.key()?).await?.unwrap().value, one);
                    None
                }
                Err(Error::Unstorable { path, .. }) => {
                    assert!(repo.get(&one.key()?).await?.is_none());
                    Some(path)
                }
                Err(other) => return Err(other),
            }
        }};
    }
    let refused = |path: &str| Some(path.to_owned());
    // DynamoDB takes 400 KiB, also through a named connection. Firestore takes more.
    let record = refused("the record");
    assert_eq!(
        outcome!(OnDynamo, |e| e.note = "x".repeat(400 << 10)),
        record
    );
    assert_eq!(
        outcome!(OnReporting, |e| e.note = "x".repeat(400 << 10)),
        record
    );
    assert_eq!(
        outcome!(OnFirestore, |e| e.note = "x".repeat(400 << 10)),
        None
    );
    assert_eq!(outcome!(OnDynamo, |e| e.count = u64::MAX), None);
    assert_eq!(outcome!(OnFirestore, |e| e.count = u64::MAX), None);
    assert_eq!(outcome!(OnCosmos, |e| e.count = 1 << 53), refused("count"));
    assert_eq!(outcome!(OnMemory, |e| e.count = u64::MAX), None);
    // MongoDB stores NaN, but the JSON text in memory cannot.
    assert_eq!(outcome!(OnMongo, |e| e.ratio = f64::NAN), refused("ratio"));
    assert_eq!(outcome!(OnMemory, |e| e.ratio = f64::NAN), refused("ratio"));
    // "P" and 63 bytes are the 64 bytes that Oracle documents.
    assert_eq!(outcome!(OnOracle, |e| e.id = "x".repeat(63)), None);
    let long = outcome!(OnOracle, |e| e.id = "x".repeat(64));
    assert_eq!(long, refused("the key"));
    assert_eq!(outcome!(OnBigtable, |e| e.id = "x".repeat(64)), None);
    Ok(())
}

#[tokio::test]
async fn one_name_is_one_table_in_memory() -> Result<()> {
    let db = memory(TableNames::as_declared());
    let one = OnDynamo::new("id");
    let first = db.repository_here::<OnDynamo>().await?;
    let again = db.repository_here::<OnDynamo>().await?;
    let dynamic = db.repository_dyn::<OnDynamo>().await?;
    let other = db.repository_here::<OnMongo>().await?;
    first.create(&one).await?;
    let row = again.get(&one.key()?).await?.unwrap();
    assert_eq!(row.value, one);
    assert!(dynamic.get(&one.key()?).await?.is_some());
    assert!(other.get(&one.key()?).await?.is_some());
    again.replace(&row).await?;
    assert!(matches!(first.replace(&row).await, Err(Error::Conflict)));
    // One physical name is one table, also where the declared names differ.
    let names = TableNames::as_declared().exact::<OnDynamo>("one");
    let names = names.exact::<Match>("one");
    let named = Database::<Second>::new(MemoryTables::default(), names.clone());
    let merged = memory(names);
    macro_rules! shares_the_table {
        ($db:expr) => {
            let dynamo = $db.repository_here::<OnDynamo>().await?;
            dynamo.create(&one).await?;
            let matches = $db.repository_here::<Match>().await?;
            let read = matches.get(&one.key()?).await.map(|row| row.is_some());
            assert!(matches!(read, Err(Error::Json(_))), "{read:?}");
        };
    }
    shares_the_table!(merged);
    shares_the_table!(named);
    // Another name, and another `MemoryTables`, are other tables.
    assert!(
        db.repository_here::<Match>()
            .await?
            .get(&one.key()?)
            .await?
            .is_none()
    );
    let elsewhere = memory(TableNames::as_declared());
    let elsewhere = elsewhere.repository_here::<OnDynamo>().await?;
    assert!(elsewhere.get(&one.key()?).await?.is_none());
    Ok(())
}

/// A database that Keyloom does not know, defined outside its source.
enum Shelf {}
impl Service for Shelf {
    const ID: &'static str = "example/shelf";
    const LIMITS: Limits = Limits::TEXT.with_max_key_bytes(50);
    fn check_table(name: &str) -> Result<(), &'static str> {
        if name.len() < 10 {
            Ok(())
        } else {
            Err("at most 9 bytes")
        }
    }
}
/// The version is a `String`, as in `Memory`.
struct ShelfAdapter(Memory);
impl<T: Entity> Backend<T> for ShelfAdapter {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        self.0.read(k).await
    }
    async fn write(&self, k: &Key, t: &T, v: Option<&String>) -> Result<String> {
        Shelf::LIMITS.check(t)?;
        self.0.write(k, t, v).await
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        Backend::<T>::remove(&self.0, k, v).await
    }
}
impl Connect for Shelf {
    type Connection = MemoryTables;
    type Adapter<T: Mapped> = ShelfAdapter;
    async fn open<T: Mapped>(all: &MemoryTables, table: &str) -> Result<ShelfAdapter> {
        Memory::open::<T>(all, table).await.map(ShelfAdapter)
    }
}

#[tokio::test]
async fn a_service_from_outside_plugs_in() -> Result<()> {
    let db = Database::<Shelf>::new(MemoryTables::default(), TableNames::as_declared());
    local_contract(&db.repository_here::<Match>().await?).await?;
    local_contract(&db.repository_dyn::<Match>().await?).await?;
    // Its own limits and its own rule, also where an entity declares it and runs in memory.
    let long = OnShelf::new(&"x".repeat(50));
    let declared: Repository<OnShelf> = db.repository().await?;
    let tests = memory(TableNames::as_declared());
    let tests = tests.repository_here::<OnShelf>().await?;
    for outcome in [declared.create(&long).await, tests.create(&long).await] {
        assert!(matches!(outcome, Err(Error::Unstorable { path, .. }) if path == "the key"));
    }
    let names = || TableNames::affixed("long_", "");
    let db = Database::<Shelf>::new(MemoryTables::default(), names());
    refused(db.table_name::<OnShelf>());
    refused(memory(names()).table_name::<OnShelf>());
    Ok(())
}

#[tokio::test]
async fn a_snapshot_of_another_adapter_is_refused() -> Result<()> {
    let game = sample();
    let k = game.key()?;
    let memory = DynBackend::new(Memory::default());
    let a = DynRepository::<Match>::new(memory.clone());
    let b = DynRepository::<Match>::new(DynBackend::new(ShelfAdapter(Memory::default())));
    a.create(&game).await?;
    b.create(&game).await?;
    let mut row = a.get(&k).await?.unwrap();
    row.value.score = 9;
    // Both tokens are a `String`, so only the adapter tells them apart.
    for outcome in [
        b.replace(&row).await,
        b.save(&mut row).await,
        b.delete(&row).await,
    ] {
        assert!(
            matches!(outcome, Err(Error::ForeignSnapshot)),
            "{outcome:?}"
        );
    }
    assert_eq!(b.get(&k).await?.unwrap().value, game);
    // The refused save left the snapshot usable where it came from.
    a.save(&mut row).await?;
    // A clone is the same store, and the adapter inside can be reached.
    let same = DynRepository::<Match>::new(memory);
    assert_eq!(same.get(&k).await?.unwrap().value.score, 9);
    assert!(same.backend().downcast_ref::<Memory>().is_some());
    assert!(same.backend().downcast_ref::<ShelfAdapter>().is_none());
    // The same adapter on another store does not know the version.
    let other = DynRepository::<Match>::new(DynBackend::new(Memory::default()));
    other.create(&game).await?;
    assert!(matches!(other.replace(&row).await, Err(Error::Conflict)));
    Ok(())
}

/// What an application writes to choose a database when it starts.
#[tokio::test]
async fn an_id_from_the_configuration_chooses_the_database() -> Result<()> {
    struct Connections {
        memory: Database<Memory>,
        shelf: Database<Shelf>,
    }
    impl Connections {
        async fn open<T: Mapped>(&self, choice: Option<&str>) -> Option<Result<DynRepository<T>>> {
            Some(match choice.unwrap_or(<T::Service as Service>::ID) {
                Memory::ID => self.memory.repository_dyn().await,
                Shelf::ID => self.shelf.repository_dyn().await,
                _ => return None,
            })
        }
    }
    let connections = Connections {
        memory: memory(TableNames::as_declared()),
        shelf: Database::new(MemoryTables::default(), TableNames::as_declared()),
    };
    let one = OnShelf::new("id");
    let declared = connections.open::<OnShelf>(None).await.unwrap()?;
    let chosen = connections.open::<OnShelf>(Some("memory")).await.unwrap()?;
    assert!(declared.backend().downcast_ref::<ShelfAdapter>().is_some());
    assert!(chosen.backend().downcast_ref::<Memory>().is_some());
    declared.create(&one).await?;
    assert!(chosen.get(&one.key()?).await?.is_none());
    assert!(connections.open::<Match>(None).await.is_none());
    Ok(())
}
