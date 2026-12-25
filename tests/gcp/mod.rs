#![cfg(any(feature = "firestore", feature = "bigtable-emulator"))]
use super::*;
use gcloud_sdk::{GoogleApi, google_cloud_auth::credentials::anonymous};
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
}
impl Entity for Probe {
    fn key(&self) -> Result<Key> {
        Key::new(&self.partition, &self.id)
    }
}
/// Every valid key must be storable, including names that Google reserves, such as `__a#b__`.
async fn accepts_every_key<B: Backend<Probe>>(repo: &Repository<Probe, B>) -> Result<()> {
    let long = "x".repeat(128);
    for (partition, id) in [
        (".", "."),
        ("..", ".."),
        ("__a", "b__"),
        ("__a__", "__b__"),
        (&long, &long),
    ] {
        let probe = Probe {
            partition: partition.into(),
            id: id.into(),
            number: u64::MAX,
            float: 3.9285714285714293,
        };
        repo.create(&probe).await?;
        let row = repo.get(&probe.key()?).await?.unwrap();
        assert_eq!(row.value, probe);
        repo.delete(&row).await?;
    }
    Ok(())
}

/// Forwards TCP to `upstream`. Once armed, it holds back what the server sends and breaks the
/// connection after 500 ms. Later connections work again, so a client that resends would succeed.
async fn lossy_proxy(upstream: &'static str) -> (String, Arc<AtomicBool>) {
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
/// The write commits and the answer is lost. The caller must see neither success nor a conflict,
/// and the write must not be sent again.
async fn lost_answers_are_not_conflicts<B: Backend<Match>>(
    direct: &Repository<Match, B>,
    lossy: &Repository<Match, B>,
    armed: &AtomicBool,
) -> Result<()> {
    let mut game = sample();
    game.match_id = unique();
    let k = game.key()?;
    assert!(lossy.get(&k).await?.is_none());

    armed.store(true, SeqCst);
    let outcome = lossy.create(&game).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    let mut row = lossy.get(&k).await?.expect("the create was applied");

    row.value.score = 7;
    armed.store(true, SeqCst);
    let outcome = lossy.replace(&row).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    let row = lossy.get(&k).await?.unwrap();
    assert_eq!(row.value.score, 7, "the replace was applied");

    armed.store(true, SeqCst);
    let outcome = lossy.delete(&row).await;
    assert!(matches!(outcome, Err(Error::Storage(_))), "{outcome:?}");
    assert!(direct.get(&k).await?.is_none(), "the delete was applied");
    Ok(())
}

#[cfg(feature = "firestore")]
mod firestore {
    use super::*;
    use gcloud_sdk::google::firestore::v1::firestore_client::FirestoreClient;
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
        contract(&repository(emulator(), &unique()).await).await?;
        accepts_every_key(&repository(emulator(), &unique()).await).await
    }
    #[tokio::test]
    #[ignore = "requires the Firestore emulator at 127.0.0.1:18082"]
    async fn firestore_lost_answers() -> Result<()> {
        let (proxy, armed) = lossy_proxy(emulator()).await;
        let collection = unique();
        let direct = repository(emulator(), &collection).await;
        let lossy = repository(&proxy, &collection).await;
        lost_answers_are_not_conflicts(&direct, &lossy, &armed).await
    }
}

#[cfg(feature = "bigtable-emulator")]
mod bigtable {
    use super::*;
    use bigtable_rs::bigtable::BigTableConnection;
    use gcloud_sdk::google::bigtable::admin::v2::{
        ColumnFamily, CreateTableRequest, DeleteTableRequest, Table,
        bigtable_table_admin_client::BigtableTableAdminClient,
    };
    use keyloom::gcp::bigtable::Bigtable;

    const EMULATOR: &str = "127.0.0.1:18086";

    fn repository<T: Entity>(address: &str, table: &str) -> Repository<T, Bigtable> {
        let connection = BigTableConnection::new_with_emulator(
            address,
            "keyloom-local",
            "local",
            false,
            1,
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        // The emulator ignores app profiles.
        Repository::new(Bigtable::new(connection.client(), table, "entity.v1", ""))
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
                    column_families: [family("entity.v1")].into(),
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
            contract(&repository(EMULATOR, table)).await?;
            accepts_every_key(&repository(EMULATOR, table)).await
        })
        .await
    }
    #[tokio::test]
    #[ignore = "requires the Bigtable emulator at 127.0.0.1:18086"]
    async fn bigtable_lost_answers() -> Result<()> {
        with_table(async |table| {
            let (proxy, armed) = lossy_proxy(EMULATOR).await;
            let direct = repository(EMULATOR, table);
            let lossy = repository(&proxy, table);
            lost_answers_are_not_conflicts(&direct, &lossy, &armed).await
        })
        .await
    }
}
