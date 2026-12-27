//! Optional mapping from an entity to a logical table and its default database service.
//!
//! A service is an empty type such as [`crate::aws::DynamoDb`]. It needs no Cargo feature and no
//! SDK. The adapter behind the feature implements [`Connect`] for it.
use crate::{
    Backend, DynBackend, DynRepository, Entity, Error, Limits, Memory, Repository, Result, Rows,
    marshal::JsonText,
};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::Mutex,
};

/// Extra top-level string attributes for a secondary index.
pub type Attributes = Vec<(&'static str, String)>;

/// A provider and one of its databases, as one type.
pub trait Service: Send + Sync + 'static {
    /// Stable, `provider/service`. For configuration and messages.
    const ID: &'static str;
    /// The values, the record size and the key length that it can hold.
    const LIMITS: Limits;
    /// The service's own naming rule. The error is the rule, as a sentence.
    fn check_table(name: &str) -> Result<(), &'static str>;
}

/// Eloquent's `$table` and `$connection`. An `Entity` without it still works with
/// [`Repository::new`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` declares no table and no default service",
    note = "implement `keyloom::Mapped`, or build the adapter and call `Repository::new`"
)]
pub trait Mapped: Entity + 'static {
    /// Logical name. [`TableNames`] turns it into the name of one environment.
    const TABLE: &'static str;
    type Service: Service;
    /// Every repository opened through [`Database`] writes these on DynamoDB, so a replace cannot
    /// drop them. The other services ignore them today.
    fn index_attributes(&self) -> Result<Attributes> {
        Ok(Vec::new())
    }
}

/// Ties a service to its client and its adapter.
#[diagnostic::on_unimplemented(
    message = "no adapter is compiled in for the service `{Self}`",
    note = "enable the Cargo feature of that database, for example `keyloom/dynamodb`"
)]
pub trait Connect: Service {
    /// The SDK client plus the deployment settings, such as a database or a column family.
    type Connection: Send + Sync;
    type Adapter<T: Mapped>: Backend<T>;
    /// Refuses a physical table name that the service does not accept. In memory, the rule is
    /// that of the service that `T` declares. The connection only gives the limits of its own
    /// names, and nothing is sent.
    fn accept_table<T: Mapped>(_connection: &Self::Connection, name: &str) -> Result<()> {
        checked::<Self>(name)
    }
    /// `table` is the physical name and has passed `accept_table`.
    fn open<T: Mapped>(
        connection: &Self::Connection,
        table: &str,
    ) -> impl Future<Output = Result<Self::Adapter<T>>> + Send;
}

/// A second connection to a service, such as another AWS account. An entity can declare it, and a
/// `Database` of it is another type, so `repository` cannot mix up the two connections.
// Every NamedConnection is a Connect, so the compiler reports a missing feature with this trait.
#[diagnostic::on_unimplemented(
    message = "no adapter is compiled in for the service `{Self}`",
    note = "enable the Cargo feature of that database, for example `keyloom/dynamodb`"
)]
pub trait NamedConnection: Send + Sync + 'static {
    /// Different from every other [`Service::ID`] in the application. Keyloom cannot check this.
    const ID: &'static str;
    type Service: Service;
}
impl<N: NamedConnection> Service for N {
    const ID: &'static str = N::ID;
    const LIMITS: Limits = N::Service::LIMITS;
    fn check_table(name: &str) -> Result<(), &'static str> {
        N::Service::check_table(name)
    }
}
impl<N: NamedConnection<Service: Connect>> Connect for N {
    type Connection = <N::Service as Connect>::Connection;
    type Adapter<T: Mapped> = <N::Service as Connect>::Adapter<T>;
    fn accept_table<T: Mapped>(c: &Self::Connection, name: &str) -> Result<()> {
        N::Service::accept_table::<T>(c, name).map_err(|error| match error {
            // Two connections to one service can have different table names, so say which one.
            Error::InvalidTable {
                name,
                service,
                rule,
            } if service == N::Service::ID => Error::InvalidTable {
                name,
                service: N::ID,
                rule,
            },
            other => other,
        })
    }
    async fn open<T: Mapped>(c: &Self::Connection, table: &str) -> Result<Self::Adapter<T>> {
        N::Service::open(c, table).await
    }
}

/// One connection to one service, and the table names of one environment.
pub struct Database<S: Connect> {
    connection: S::Connection,
    tables: TableNames,
}
impl<S: Connect> Database<S> {
    pub fn new(connection: S::Connection, tables: TableNames) -> Self {
        Self { connection, tables }
    }
    /// The checked physical name, for code that builds an adapter itself.
    pub fn table_name<T: Mapped>(&self) -> Result<String> {
        let name = self.tables.resolve(T::TABLE);
        S::accept_table::<T>(&self.connection, &name)?;
        Ok(name)
    }
    /// Opens the entity on the service it declares. Any other service is a compile error.
    pub async fn repository<T: Mapped<Service = S>>(&self) -> Result<Repository<T>> {
        self.repository_here().await
    }
    /// Opens the entity here, whatever service it declares.
    pub async fn repository_here<T: Mapped>(&self) -> Result<Repository<T, S::Adapter<T>>> {
        let table = self.table_name::<T>()?;
        let adapter = S::open(&self.connection, &table).await?;
        Ok(Repository::new(adapter))
    }
    /// The same behind one type for every service, for a choice made when the program starts.
    pub async fn repository_dyn<T: Mapped>(&self) -> Result<DynRepository<T>> {
        let adapter = self.repository_here::<T>().await?.backend;
        Ok(Repository::new(DynBackend::new(adapter)))
    }
}

/// How one environment names its tables. There is no `Default`, so an absent prefix is written down.
#[derive(Clone, Debug)]
pub struct TableNames {
    prefix: String,
    suffix: String,
    exact: BTreeMap<&'static str, String>,
}
impl TableNames {
    pub fn as_declared() -> Self {
        Self::affixed("", "")
    }
    pub fn affixed(prefix: impl Into<String>, suffix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            suffix: suffix.into(),
            exact: BTreeMap::new(),
        }
    }
    /// Uses `name` as it is, for every entity that shares the table of `T`. The last call counts.
    pub fn exact<T: Mapped>(mut self, name: impl Into<String>) -> Self {
        self.exact.insert(T::TABLE, name.into());
        self
    }
    fn resolve(&self, table: &str) -> String {
        match self.exact.get(table) {
            Some(name) => name.clone(),
            None => format!("{}{table}{}", self.prefix, self.suffix),
        }
    }
}

pub(crate) fn checked<S: Service + ?Sized>(name: &str) -> Result<()> {
    S::check_table(name).map_err(|rule| invalid::<S>(name, rule))
}
pub(crate) fn invalid<S: Service + ?Sized>(name: &str, rule: &'static str) -> Error {
    Error::InvalidTable {
        name: name.into(),
        service: S::ID,
        rule,
    }
}
/// ASCII letters, digits and the bytes in `more`.
pub(crate) fn words(name: &str, more: &[u8]) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
}
pub(crate) fn rule(ok: bool, rule: &'static str) -> Result<(), &'static str> {
    if ok { Ok(()) } else { Err(rule) }
}

/// For an entity that lives in memory only. Any other entity brings the rules of its own service.
impl Service for Memory {
    const ID: &'static str = "memory";
    const LIMITS: Limits = Limits::TEXT;
    fn check_table(name: &str) -> Result<(), &'static str> {
        rule(!name.is_empty(), "not empty")
    }
}

/// Named in-memory tables. Repositories that open the same name see the same records.
#[derive(Default)]
pub struct MemoryTables(Mutex<HashMap<String, Rows>>);
impl Connect for Memory {
    type Connection = MemoryTables;
    type Adapter<T: Mapped> = Memory;
    fn accept_table<T: Mapped>(_: &MemoryTables, name: &str) -> Result<()> {
        checked::<T::Service>(name)
    }
    async fn open<T: Mapped>(all: &MemoryTables, table: &str) -> Result<Memory> {
        let mut all = all.0.lock().map_err(|_| Error::Corrupt)?;
        let rows = all.entry(table.to_owned()).or_default();
        Ok(Memory {
            rows: rows.clone(),
            codec: JsonText(T::Service::LIMITS),
        })
    }
}

/// What must not compile. `compile_fail` accepts any error, so each case has a twin that differs in
/// one place and compiles.
#[cfg(doctest)]
mod compile_time {
    macro_rules! only {
        ($name:ident: $compiles:literal, not $fails:literal) => {
            mod $name {
                only!("", $compiles);
                only!("compile_fail", $fails);
            }
        };
        ($kind:literal, $code:literal) => {
            #[doc = concat!("```", $kind, r#"
use keyloom::{*, mapping::MemoryTables};
#[derive(serde::Serialize, serde::Deserialize)]
struct Item { id: String }
impl Entity for Item {
    fn key(&self) -> Result<Key> { Key::new(&self.id, "ITEM") }
}
enum Second {}
impl NamedConnection for Second {
    const ID: &'static str = "second";
    type Service = Memory;
}
"#, $code, "\n```")]
            const _: () = ();
        };
    }
    only!(another_service:
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = Memory; }
           async fn open(db: Database<Memory>) { db.repository::<Item>().await; }"#, not
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = MongoDb; }
           async fn open(db: Database<Memory>) { db.repository::<Item>().await; }"#);
    only!(another_connection_to_the_service:
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = Second; }
           async fn open(db: Database<Second>) { db.repository::<Item>().await; }"#, not
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = Second; }
           async fn open(db: Database<Memory>) { db.repository::<Item>().await; }"#);
    only!(another_client:
        r#"Database::<Memory>::new(MemoryTables::default(), TableNames::as_declared());"#, not
        r#"Database::<Memory>::new(String::default(), TableNames::as_declared());"#);
    only!(no_naming:
        r#"Database::<Memory>::new(Default::default(), TableNames::as_declared());"#, not
        r#"Database::<Memory>::new(Default::default(), Default::default());"#);
    only!(a_pair_that_does_not_exist:
        r#"type Service = gcp::FirestoreNative;"#, not
        r#"type Service = aws::FirestoreNative;"#);
    only!(no_table:
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = Memory; }"#, not
        r#"impl Mapped for Item { type Service = Memory; }"#);
    only!(no_declaration:
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = Memory; }
           async fn open(db: Database<Memory>) { db.repository_here::<Item>().await; }"#, not
        r#"async fn open(db: Database<Memory>) { db.repository_here::<Item>().await; }"#);
    #[cfg(not(feature = "dynamodb"))]
    only!(no_feature:
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = aws::DynamoDb; }
           async fn open(db: Database<Memory>) { db.repository_here::<Item>().await; }"#, not
        r#"impl Mapped for Item { const TABLE: &'static str = "items"; type Service = aws::DynamoDb; }
           async fn open(db: Database<aws::DynamoDb>) { db.repository_here::<Item>().await; }"#);
}
