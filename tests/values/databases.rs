//! The table on every local database, at the addresses of `compose.yaml`.
#[allow(unused_imports)] // Unused when no adapter is enabled.
use super::*;

#[allow(dead_code)] // Unused when no adapter is enabled.
fn unique() -> String {
    format!("values_{}", uuid::Uuid::new_v4().simple())
}

#[cfg(feature = "dynamodb")]
mod dynamodb {
    use super::*;
    use aws_sdk_dynamodb::{
        Client, Config,
        config::{BehaviorVersion, Credentials, Region},
        types::{
            AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType::S,
        },
    };
    use keyloom::aws::dynamodb::Dynamo;

    struct Table<const TYPED: bool>(Client, String);
    impl<const TYPED: bool> Table<TYPED> {
        fn adapter<T>(&self) -> Dynamo<T> {
            let adapter = Dynamo::new(self.0.clone(), &self.1);
            if TYPED {
                adapter.with_typed_attributes()
            } else {
                adapter
            }
        }
    }
    impl<const TYPED: bool> Store for Table<TYPED> {
        const NAME: &'static str = if TYPED {
            "DynamoDB with typed attributes"
        } else {
            "DynamoDB"
        };
        /// 400 KiB without what is around the text and the other fields of the item.
        const LONGEST_TEXT: Option<usize> = Some((400 << 10) - if TYPED { 13 } else { 21 } - 56);
        const TYPED: bool = TYPED;
        fn expected<'a>(name: &str, columns: [Expect<'a>; 3]) -> Expect<'a> {
            if TYPED {
                typed::expected(name, columns, false)
            } else {
                columns[Self::COLUMN]
            }
        }
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            self.adapter()
        }
        async fn drop_table(self) -> Result<()> {
            let request = self.0.delete_table().table_name(self.1);
            request.send().await.map_err(Error::storage)?;
            Ok(())
        }
    }
    #[tokio::test]
    #[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
    async fn values_on_dynamodb() -> Result<()> {
        values::<false>().await
    }
    #[tokio::test]
    #[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
    async fn values_on_dynamodb_as_attributes() -> Result<()> {
        values::<true>().await
    }
    async fn values<const TYPED: bool>() -> Result<()> {
        let config = Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url("http://127.0.0.1:18000")
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("local", "local", None, None, "local"))
            .build();
        let client = Client::from_conf(config);
        let table = unique();
        let mut create = client
            .create_table()
            .table_name(&table)
            .billing_mode(BillingMode::PayPerRequest);
        for (name, kind) in [("pk", KeyType::Hash), ("id", KeyType::Range)] {
            let key = KeySchemaElement::builder().attribute_name(name);
            let text = AttributeDefinition::builder().attribute_name(name);
            create = create
                .key_schema(key.key_type(kind).build().unwrap())
                .attribute_definitions(text.attribute_type(S).build().unwrap());
        }
        create.send().await.map_err(Error::storage)?;
        let table = Table::<TYPED>(client, table);
        let index = index_attributes_count(&table).await;
        every_value(table).await?;
        index
    }
    async fn index_attributes_count<const TYPED: bool>(table: &Table<TYPED>) -> Result<()> {
        let (name, value) = ("gsi1pk", "x".repeat(1000));
        let longest = Table::<TYPED>::LONGEST_TEXT.unwrap() - name.len() - value.len();
        let adapter = table.adapter();
        let repo = Repository::new(
            adapter.with_projection(move |_: &Row<String>| Ok(vec![(name, value.clone())])),
        );
        let largest = row("large", "x".repeat(longest));
        repo.create(&largest).await?;
        let stored = repo.get(&largest.key()?).await?.unwrap();
        repo.delete(&stored).await?;
        let larger = row("large", "x".repeat(longest + 1));
        assert_eq!(refusal(repo.create(&larger).await).0, "the record");
        Ok(())
    }
}

#[cfg(feature = "mongo")]
mod mongo {
    use super::*;
    use keyloom::mongo::Mongo;
    use mongodb::{Client, Collection, bson::Document};

    struct Table(Collection<Document>);
    impl Store for Table {
        const NAME: &'static str = "MongoDB";
        const COLUMN: usize = 2;
        /// 16 MiB without the other fields of the document.
        const LONGEST_TEXT: Option<usize> = Some((16 << 20) - 104);
        const NOT_FROM_BSON: Expect<'static> = No("the record");
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            Mongo(self.0.clone())
        }
        async fn drop_table(self) -> Result<()> {
            self.0.drop().await.map_err(Error::storage)
        }
    }
    #[tokio::test]
    #[ignore = "requires local MongoDB at 127.0.0.1:27018"]
    async fn values_on_mongo() -> Result<()> {
        let client = Client::with_uri_str(
            "mongodb://127.0.0.1:27018/?directConnection=true&serverSelectionTimeoutMS=3000",
        )
        .await
        .map_err(Error::storage)?;
        every_value(Table(client.database("keyloom_test").collection(&unique()))).await
    }
}

#[cfg(feature = "cosmos-emulator")]
mod cosmos {
    use super::*;
    use azure_core::credentials::Secret;
    use azure_data_cosmos::{
        AccountEndpoint, AccountReference, CosmosClient, RoutingStrategy,
        clients::{ContainerClient, DatabaseClient},
        models::ContainerProperties,
        options::BinaryEncodingOptions,
    };
    use keyloom::azure::cosmos::Cosmos;

    /// The SDK sends and receives a binary form of JSON unless the client turns it off.
    struct Table<const BINARY: bool>(DatabaseClient, ContainerClient);
    impl<const BINARY: bool> Store for Table<BINARY> {
        const NAME: &'static str = if BINARY {
            "Cosmos DB in the binary form"
        } else {
            "Cosmos DB in the text form"
        };
        const COLUMN: usize = 1;
        /// 2 MiB without the JSON around the text, the fields of the row and the key.
        const LONGEST_TEXT: Option<usize> = Some((2 << 20) - 21 - 34);
        /// The emulator counts the binary form, which is two bytes longer here.
        const UNCOUNTED: usize = if BINARY { 2 } else { 0 };
        const OPTIONAL_KEYS: Expect<'static> = if BINARY { No("the record") } else { Same };
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            Cosmos(self.1.clone())
        }
        async fn drop_table(self) -> Result<()> {
            self.0.delete(None).await.map_err(Error::storage)?;
            Ok(())
        }
    }
    async fn values<const BINARY: bool>() -> Result<()> {
        let endpoint: AccountEndpoint = "http://localhost:8081".parse().map_err(Error::storage)?;
        // Microsoft's public local emulator key. No cloud account is used.
        let key = "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";
        let account = AccountReference::with_authentication_key(endpoint, Secret::from(key));
        let mut builder = CosmosClient::builder();
        if !BINARY {
            let text = BinaryEncodingOptions::new().with_enabled(false);
            builder = builder.with_binary_encoding_options(text);
        }
        let client = builder
            .build(account, RoutingStrategy::ProximityTo("West US".into()))
            .await
            .map_err(Error::storage)?;
        let name = unique();
        let created = client.create_database(&name, None).await;
        created.map_err(Error::storage)?;
        let db = client.database_client(&name);
        let container = async {
            let properties = ContainerProperties::new("values", "/pk".into());
            db.create_container(properties, None).await?;
            db.container_client("values", None).await
        }
        .await;
        match container {
            Ok(container) => every_value(Table::<BINARY>(db, container)).await,
            Err(e) => {
                db.delete(None).await.map_err(Error::storage)?;
                Err(Error::storage(e))
            }
        }
    }
    #[tokio::test]
    #[ignore = "requires Azure Cosmos DB Linux emulator vNext at localhost:8081"]
    async fn values_on_cosmos_as_text() -> Result<()> {
        values::<false>().await
    }
    #[tokio::test]
    #[ignore = "requires Azure Cosmos DB Linux emulator vNext at localhost:8081"]
    async fn values_on_cosmos_in_binary_form() -> Result<()> {
        values::<true>().await
    }
}

#[cfg(feature = "firestore")]
mod firestore {
    use super::*;
    use gcloud_sdk::{
        GoogleApi, google::firestore::v1::firestore_client::FirestoreClient,
        google_cloud_auth::credentials::anonymous,
    };
    use keyloom::gcp::firestore::{Client, Firestore};

    const DATABASE: &str = "projects/keyloom-local/databases/(default)";
    struct Table(Client, String);
    impl Store for Table {
        const NAME: &'static str = "Firestore";
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            Firestore::new(self.0.clone(), DATABASE, &self.1)
        }
        /// A collection without documents does not exist.
        async fn drop_table(self) -> Result<()> {
            Ok(())
        }
    }
    #[tokio::test]
    #[ignore = "requires the Firestore emulator at 127.0.0.1:18082"]
    async fn values_on_firestore() -> Result<()> {
        let client = GoogleApi::from_function_with_credentials(
            FirestoreClient::new,
            "http://127.0.0.1:18082",
            Some(DATABASE.into()),
            anonymous::Builder::new().build(),
        )
        .await
        .map_err(Error::storage)?;
        every_value(Table(client, unique())).await
    }
}

#[cfg(feature = "bigtable-emulator")]
mod bigtable {
    use super::*;
    use bigtable_rs::bigtable::{BigTable, BigTableConnection};
    use gcloud_sdk::{
        GoogleApi, GoogleAuthMiddleware,
        google::bigtable::admin::v2::{
            ColumnFamily, CreateTableRequest, DeleteTableRequest, Table as NewTable,
            bigtable_table_admin_client::BigtableTableAdminClient,
        },
        google_cloud_auth::credentials::anonymous,
    };
    use keyloom::gcp::bigtable::Bigtable;
    use std::time::Duration;

    type Admin = GoogleApi<BigtableTableAdminClient<GoogleAuthMiddleware>>;
    const EMULATOR: &str = "127.0.0.1:18086";
    const PARENT: &str = "projects/keyloom-local/instances/local";
    struct Table(Admin, BigTable, String);
    impl Store for Table {
        const NAME: &'static str = "Bigtable";
        /// 100 MiB without the JSON around the text.
        const LONGEST_TEXT: Option<usize> = Some((100 << 20) - 21);
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            // The emulator ignores app profiles.
            Bigtable::new(self.1.clone(), &self.2, "entity", "")
        }
        async fn drop_table(self) -> Result<()> {
            let name = format!("{PARENT}/tables/{}", self.2);
            let request = DeleteTableRequest { name };
            let deleted = self.0.get().delete_table(request).await;
            deleted.map_err(Error::storage)?;
            Ok(())
        }
    }
    #[tokio::test]
    #[ignore = "requires the Bigtable emulator at 127.0.0.1:18086"]
    async fn values_on_bigtable() -> Result<()> {
        let admin = GoogleApi::from_function_with_credentials(
            BigtableTableAdminClient::new,
            format!("http://{EMULATOR}"),
            None,
            anonymous::Builder::new().build(),
        )
        .await
        .map_err(Error::storage)?;
        let table = unique();
        let request = CreateTableRequest {
            parent: PARENT.into(),
            table_id: table.clone(),
            table: Some(NewTable {
                column_families: [("entity".into(), ColumnFamily::default())].into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let created = admin.get().create_table(request).await;
        created.map_err(Error::storage)?;
        let timeout = Some(Duration::from_secs(60));
        let client = BigTableConnection::new_with_emulator(
            EMULATOR,
            "keyloom-local",
            "local",
            false,
            1,
            timeout,
        )
        .unwrap()
        .client();
        every_value(Table(admin, client, table)).await
    }
}

#[cfg(feature = "oracle-nosql")]
mod oracle {
    use super::*;
    use keyloom::oracle::nosql::OracleNosql;
    use oracle_nosql_rust_sdk::{Handle, HandleBuilder, HandleMode, TableRequest};

    struct Table(Handle, String);
    impl Table {
        async fn run(&self, statement: &str) -> Result<()> {
            TableRequest::new(&self.1)
                .statement(statement)
                .execute(&self.0)
                .await
                .map_err(Error::storage)?
                .wait_for_completion_ms(&self.0, 30000, 300)
                .await
                .map_err(Error::storage)?;
            Ok(())
        }
    }
    impl Store for Table {
        const NAME: &'static str = "Oracle NoSQL";
        const KEY_OF_65: Expect<'static> = No("the key");
        fn backend<T: Entity + 'static>(&self) -> impl Backend<T> {
            OracleNosql::new(self.0.clone(), &self.1)
        }
        async fn drop_table(self) -> Result<()> {
            self.run(&format!("DROP TABLE {}", self.1)).await
        }
    }
    #[tokio::test]
    #[ignore = "requires local Oracle NoSQL HTTP proxy at 127.0.0.1:18081"]
    async fn values_on_oracle() -> Result<()> {
        let handle = HandleBuilder::new()
            .mode(HandleMode::Onprem)
            .map_err(Error::storage)?
            .endpoint("http://127.0.0.1:18081")
            .map_err(Error::storage)?
            .build()
            .await
            .map_err(Error::storage)?;
        let table = Table(handle, unique());
        let columns = "pk STRING, id STRING, payload STRING, PRIMARY KEY (SHARD(pk), id)";
        table
            .run(&format!("CREATE TABLE {} ({columns})", table.1))
            .await?;
        every_value(table).await
    }
}
