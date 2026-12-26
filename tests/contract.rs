#[path = "../examples/tournament/model.rs"]
mod model;
use keyloom::{
    Backend, Connect, Database, Entity, Error, Key, Memory, Repository, Result, TableNames,
    keys::{Shards, composite},
};
use model::{Index, Layout, Match, sample};

mod gcp;
mod support;
use support::local_contract;

/// Both targets are fixed loopback addresses, so no setting can reach a cloud account.
#[allow(dead_code)] // Unused when no enabled adapter has a Floci target.
fn local_endpoint(vendor: &'static str, floci: &'static str) -> &'static str {
    if use_floci() { floci } else { vendor }
}
#[allow(dead_code)] // Unused when no enabled adapter has a Floci target.
fn use_floci() -> bool {
    match std::env::var("KEYLOOM_TEST_TARGET").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("vendor") => false,
        Ok("floci") => true,
        other => panic!("KEYLOOM_TEST_TARGET must be vendor or floci, got {other:?}"),
    }
}

#[tokio::test]
async fn memory_contract() -> Result<()> {
    local_contract(&Repository::new(Memory::default())).await
}

#[test]
fn json_payloads_keep_every_float_bit() -> Result<()> {
    // serde_json changes the last digit of this value without its float_roundtrip feature.
    let value = 3.9285714285714293_f64;
    assert_eq!(
        serde_json::from_str::<f64>(&serde_json::to_string(&value)?)?,
        value
    );
    Ok(())
}

#[test]
fn reject_ambiguous_or_unbounded_keys() {
    for bad in ["", "a#b", "a/b", "x?", "x%23", "A B", &"X".repeat(129)] {
        assert!(Key::new(bad, "ok").is_err());
        assert!(composite(&[("A", bad)]).is_err());
    }
    assert!(composite(&[]).is_err());
    assert!(Shards::new(0).is_err());
    assert!(Shards::new(65).is_err());
    assert!(Shards::new(4).unwrap().partition("valid", 4).is_err());
}

#[test]
fn tournament_golden_keys() -> Result<()> {
    let m = sample();
    let index = Index {
        layout: Layout::Synthetic,
        shards: Shards::new(1)?,
    };
    let mut want = vec![
        ("gsi1pk", "TOURNAMENT#WINTER2024#REGION#NA-EAST".to_owned()),
        ("gsi1sk", "ROUND#SEMIFINALS#BRACKET#UPPER".to_owned()),
    ];
    assert_eq!(index.project(&m)?, want);
    let sharded = Index {
        shards: Shards::new(8)?,
        ..index
    };
    want[0].1.push_str("#SHARD#05");
    assert_eq!(sharded.project(&m)?, want);
    let native = Index {
        layout: Layout::Native,
        ..sharded
    };
    assert_eq!(
        native.project(&m)?,
        vec![
            ("tournamentId", "WINTER2024".into()),
            ("region", "NA-EAST".into()),
            ("bucket", "05".into()),
            ("round", "SEMIFINALS".into()),
            ("bracket", "UPPER".into())
        ]
    );
    Ok(())
}

#[test]
fn every_write_belongs_to_exactly_one_read_partition() -> Result<()> {
    let mut m = sample();
    for n in [1, 3, 8, 64] {
        for layout in [Layout::Native, Layout::Synthetic] {
            let index = Index {
                layout,
                shards: Shards::new(n)?,
            };
            let paths = index.queries(&m.group)?;
            assert_eq!(paths.len(), usize::from(n));
            for i in 0..500 {
                m.match_id = format!("M-{i}");
                let dest = index.project(&m)?;
                assert_eq!(paths.iter().filter(|p| **p == dest).count(), 1);
            }
        }
    }
    Ok(())
}

#[test]
fn skew_and_single_item_control() -> Result<()> {
    let shards = Shards::new(8)?;
    let mut counts = [0usize; 8];
    let mut hot = [0usize; 8];
    for i in 0..100_000 {
        counts[usize::from(shards.bucket(&format!("M-{i}"))?)] += 1;
        hot[usize::from(shards.bucket("M-1042")?)] += 1;
    }
    assert!(counts.iter().all(|&c| (11_875..=13_125).contains(&c)));
    assert_eq!(hot[5], 100_000);
    Ok(())
}

/// The shared contract for an entity that declares DynamoDB, on another service: once with the
/// adapter's own type, once behind the type that is the same for every service.
#[allow(dead_code)] // Unused when no adapter is enabled.
async fn mapped<S: Connect>(connection: S::Connection, table: &str) -> Result<()> {
    let names = TableNames::as_declared().exact::<Match>(table);
    let db = Database::<S>::new(connection, names);
    assert_eq!(db.table_name::<Match>()?, table);
    local_contract(&db.repository_here::<Match>().await?).await?;
    let repo = db.repository_dyn::<Match>().await?;
    local_contract(&repo).await?;

    // A snapshot from another adapter changes nothing, in either direction.
    let memory = Database::<Memory>::new(Default::default(), TableNames::as_declared());
    let memory = memory.repository_dyn().await?;
    let mut game = sample();
    game.match_id = format!("ep-{}", uuid::Uuid::new_v4().simple());
    for (from, to) in [(&repo, &memory), (&memory, &repo)] {
        from.create(&game).await?;
        to.create(&game).await?;
        let mut foreign = from.get(&game.key()?).await?.unwrap();
        foreign.value.score = 99;
        for outcome in [
            to.replace(&foreign).await,
            to.save(&mut foreign).await,
            to.delete(&foreign).await,
        ] {
            assert!(
                matches!(outcome, Err(Error::ForeignSnapshot)),
                "{outcome:?}"
            );
        }
        for repo in [from, to] {
            let row = repo.get(&game.key()?).await?.unwrap();
            assert_eq!(row.value, game);
            repo.delete(&row).await?;
        }
    }
    Ok(())
}

/// Another provider that speaks the MongoDB protocol.
#[cfg(feature = "mongo")]
enum TencentDb {}
#[cfg(feature = "mongo")]
impl keyloom::NamedConnection for TencentDb {
    const ID: &'static str = "tencent/mongodb";
    type Service = keyloom::MongoDb;
}
#[cfg(feature = "mongo")]
#[tokio::test]
#[ignore = "requires local MongoDB at 127.0.0.1:27018"]
async fn mongo_contract() -> Result<()> {
    let client = mongodb::Client::with_uri_str(
        "mongodb://127.0.0.1:27018/?directConnection=true&serverSelectionTimeoutMS=3000",
    )
    .await
    .map_err(Error::storage)?;
    let name = format!("test_{}", uuid::Uuid::new_v4().simple());
    let db = client.database("keyloom_test");
    let collection = db.collection(&name);
    let repo = Repository::new(keyloom::mongo::Mongo(collection.clone()));
    let outcome = async {
        local_contract(&repo).await?;
        mapped::<keyloom::MongoDb>(db.clone(), &name).await?;
        // MongoDB creates a missing collection, so check that the writes reach the named one.
        let names = TableNames::as_declared().exact::<Match>(&name);
        let named = Database::<keyloom::MongoDb>::new(db.clone(), names);
        let named = named.repository_here::<Match>().await?;
        named.create(&sample()).await?;
        repo.delete(&repo.get(&sample().key()?).await?.unwrap())
            .await?;
        mapped::<TencentDb>(db.clone(), &name).await
    }
    .await;
    collection.drop().await.map_err(Error::storage)?;
    // MongoDB counts the name of the database too.
    let long = "x".repeat(255 - "keyloom_test.".len());
    let opened = async |name: &str| {
        let names = TableNames::as_declared().exact::<Match>(name);
        let db = Database::<TencentDb>::new(db.clone(), names);
        let checked = db.table_name::<Match>().map_err(|e| e.to_string());
        let opened = db.repository_here::<Match>().await;
        let opened = opened.map_err(|e| e.to_string());
        assert_eq!(checked.as_ref().err(), opened.as_ref().err());
        checked
    };
    assert_eq!(opened(&long).await.as_ref(), Ok(&long));
    for name in [format!("{long}x"), "ü".repeat(126)] {
        let message = format!(
            "tencent/mongodb does not accept the table name {name:?}: \
             at most 255 bytes together with the database name"
        );
        assert_eq!(opened(&name).await, Err(message));
    }
    assert!(
        opened(".a")
            .await
            .unwrap_err()
            .contains("no . at the start")
    );
    // In bytes, 20 for the database and 1 for the dot.
    let other = client.database(&"ü".repeat(10));
    for (bytes, fits) in [(234, true), (235, false)] {
        let names = TableNames::as_declared().exact::<Match>("x".repeat(bytes));
        let other = Database::<TencentDb>::new(other.clone(), names);
        assert_eq!(other.table_name::<Match>().is_ok(), fits, "{bytes}");
    }
    outcome
}

#[cfg(feature = "dynamodb")]
mod aws {
    use super::*;
    use aws_sdk_dynamodb::{
        Client, Config,
        config::{BehaviorVersion, Credentials, Region},
        types::{
            AttributeDefinition, AttributeValue as Av, BillingMode, GlobalSecondaryIndex,
            KeySchemaElement, KeyType, Projection, ProjectionType, ScalarAttributeType,
        },
    };
    use keyloom::aws::{
        DynamoDb, DynamoDbTyped,
        dynamodb::{Dynamo, base_key},
    };
    use std::collections::{BTreeMap, BTreeSet};
    fn local_client() -> Client {
        let config = Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .endpoint_url(local_endpoint(
                "http://127.0.0.1:18000",
                "http://127.0.0.1:4566",
            ))
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("local", "local", None, None, "local"))
            .build();
        Client::from_conf(config)
    }
    fn part(name: &str, kind: KeyType) -> KeySchemaElement {
        KeySchemaElement::builder()
            .attribute_name(name)
            .key_type(kind)
            .build()
            .unwrap()
    }
    async fn create_table(client: &Client, layout: Layout, n: u8) -> Result<String> {
        let table = format!("test_{}", uuid::Uuid::new_v4().simple());
        let (partition, sort) = match layout {
            Layout::Synthetic => (vec!["gsi1pk"], vec!["gsi1sk"]),
            Layout::Native => {
                let mut pk = vec!["tournamentId", "region"];
                if n > 1 {
                    pk.push("bucket")
                }
                (pk, vec!["round", "bracket", "pk"])
            }
        };
        let mut gsi = GlobalSecondaryIndex::builder()
            .index_name("ByTournament")
            .projection(
                Projection::builder()
                    .projection_type(ProjectionType::KeysOnly)
                    .build(),
            );
        for name in &partition {
            gsi = gsi.key_schema(part(name, KeyType::Hash))
        }
        for name in &sort {
            gsi = gsi.key_schema(part(name, KeyType::Range))
        }
        let mut create = client
            .create_table()
            .table_name(&table)
            .billing_mode(BillingMode::PayPerRequest)
            .key_schema(part("pk", KeyType::Hash))
            .key_schema(part("id", KeyType::Range))
            .global_secondary_indexes(gsi.build().unwrap());
        let mut attrs = BTreeSet::from(["pk", "id"]);
        attrs.extend(partition);
        attrs.extend(sort);
        for name in attrs {
            create = create.attribute_definitions(
                AttributeDefinition::builder()
                    .attribute_name(name)
                    .attribute_type(ScalarAttributeType::S)
                    .build()
                    .unwrap(),
            );
        }
        create.send().await.map_err(Error::storage)?;
        Ok(table)
    }
    async fn exercise(layout: Layout, n: u8) -> Result<()> {
        let client = local_client();
        let table = create_table(&client, layout, n).await?;
        let index = Index {
            layout,
            shards: Shards::new(n)?,
        };
        let db = Dynamo::new(client.clone(), &table).with_projection(move |m| index.project(m));
        let repo = Repository::new(db);
        local_contract(&repo).await?;
        let mut expected = BTreeSet::new();
        for i in 0..21 {
            let mut m = sample();
            m.match_id = format!("M-{i}");
            repo.create(&m).await?;
            if i == 20 {
                let mut item = repo.get(&m.key()?).await?.unwrap();
                item.value.group.bracket = "LOWER".into();
                repo.replace(&item).await?;
            } else {
                expected.insert(m.match_id);
            }
        }
        // Force small pages. Drain every cursor on every shard, with one request in flight.
        let mut found = BTreeSet::new();
        for req in index.requests(repo.backend(), &sample().group)? {
            let mut pages = req.into_paginator().page_size(2).send();
            while let Some(page) = pages.next().await {
                for row in page.map_err(Error::storage)?.items() {
                    assert!(found.insert(base_key(row)?.partition().to_owned()));
                }
            }
        }
        assert_eq!(found, expected);
        client
            .delete_table()
            .table_name(&table)
            .send()
            .await
            .map_err(Error::storage)?;
        Ok(())
    }
    async fn in_bracket(db: &Dynamo<Match>, bracket: &str) -> Result<i32> {
        let mut group = sample().group;
        group.bracket = bracket.into();
        let index = Index {
            layout: Layout::Synthetic,
            shards: Shards::new(1)?,
        };
        let query = index.requests(db, &group)?.remove(0);
        Ok(query.send().await.map_err(Error::storage)?.count())
    }
    #[tokio::test]
    #[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
    async fn mapped_contract() -> Result<()> {
        let client = local_client();
        let table = create_table(&client, Layout::Synthetic, 1).await?;
        mapped::<DynamoDb>(client.clone(), &table).await?;

        // Every way through a `Database` keeps the record in its index.
        let names = TableNames::as_declared().exact::<Match>(&table);
        let db = Database::<DynamoDb>::new(client.clone(), names);
        let typed: Repository<Match> = db.repository().await?;
        let dynamic = db.repository_dyn::<Match>().await?;
        let adapter = dynamic.backend().downcast_ref::<Dynamo<Match>>().unwrap();
        let k = sample().key()?;
        typed.create(&sample()).await?;
        assert_eq!(in_bracket(adapter, "UPPER").await?, 1);
        let mut row = typed.get(&k).await?.unwrap();
        row.value.group.bracket = "LOWER".into();
        typed.replace(&row).await?;
        assert_eq!(in_bracket(adapter, "UPPER").await?, 0);
        assert_eq!(in_bracket(adapter, "LOWER").await?, 1);
        dynamic.replace(&dynamic.get(&k).await?.unwrap()).await?;
        assert_eq!(in_bracket(adapter, "LOWER").await?, 1);
        // Attributes that cannot be computed stop the write.
        let mut unnamed = sample();
        unnamed.match_id = "unnamed".into();
        unnamed.group.region = "no spaces".into();
        let outcome = typed.create(&unnamed).await;
        assert!(matches!(outcome, Err(Error::InvalidKey)), "{outcome:?}");
        assert!(typed.get(&unnamed.key()?).await?.is_none());
        // An adapter built by hand does not know the attributes.
        let bare = Repository::<Match, _>::new(Dynamo::new(client.clone(), &table));
        bare.replace(&bare.get(&k).await?.unwrap()).await?;
        assert_eq!(in_bracket(adapter, "LOWER").await?, 0);

        let deleted = client.delete_table().table_name(&table).send().await;
        deleted.map_err(Error::storage)?;
        Ok(())
    }
    /// One table can hold both forms of a record, and either marker reads both.
    #[tokio::test]
    #[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
    async fn typed_contract() -> Result<()> {
        let client = local_client();
        let table = create_table(&client, Layout::Synthetic, 1).await?;
        mapped::<DynamoDbTyped>(client.clone(), &table).await?;

        let names = || TableNames::as_declared().exact::<Match>(&table);
        let text = Database::<DynamoDb>::new(client.clone(), names());
        let text = text.repository_here::<Match>().await?;
        let typed = Database::<DynamoDbTyped>::new(client.clone(), names());
        let typed = typed.repository_here::<Match>().await?;
        let k = sample().key()?;
        let get = || {
            let request = client.get_item().table_name(&table);
            let key = |v: &str| Av::S(v.into());
            request.key("pk", key(k.partition())).key("id", key(k.id()))
        };
        let payload = async || {
            let item = get().send().await.map_err(Error::storage)?.item.unwrap();
            Ok::<_, Error>(item["payload"].clone())
        };
        text.create(&sample()).await?;
        assert!(payload().await?.is_s());
        let mut row = typed.get(&k).await?.unwrap();
        assert_eq!(row.value, sample());
        // The first write through the other marker converts the record.
        typed.replace(&row).await?;
        let map = payload().await?;
        let map = map.as_m().unwrap();
        assert_eq!(map["match_id"], Av::S(sample().match_id));
        assert_eq!(map["score"], Av::N(sample().score.to_string()));
        assert_eq!(
            map["group"].as_m().unwrap()["region"],
            Av::S(sample().group.region)
        );
        assert_eq!(in_bracket(typed.backend(), "UPPER").await?, 1);
        // Another program can use one field in an expression.
        let one = get().projection_expression("payload.score").send().await;
        let one = one.map_err(Error::storage)?.item.unwrap();
        assert_eq!(one["payload"].as_m().unwrap().len(), 1);
        row = text.get(&k).await?.unwrap();
        assert_eq!(row.value, sample());
        text.replace(&row).await?;
        assert!(payload().await?.is_s());

        // Keyloom writes none of these, and a `replace` would change their type.
        for other in [
            Av::Ss(vec!["a".into()]),
            Av::Ns(vec!["1".into()]),
            Av::L(vec![]),
        ] {
            let field = |v| Av::M([("score".to_owned(), v)].into());
            for payload in [field(other.clone()), other] {
                let request = client.put_item().table_name(&table);
                let request = request
                    .item("pk", Av::S(k.partition().into()))
                    .item("id", Av::S(k.id().into()))
                    .item("rev", Av::S("1".into()))
                    .item("payload", payload);
                request.send().await.map_err(Error::storage)?;
                assert!(typed.get(&k).await.is_err());
                assert!(text.get(&k).await.is_err());
            }
        }
        fits_one_form_only(&client, &table).await?;
        fills_the_item(&client, &table).await?;
        let deleted = client.delete_table().table_name(&table).send().await;
        deleted.map_err(Error::storage)?;
        Ok(())
    }
    /// A `replace` converts a record only if the value fits the new form.
    async fn fits_one_form_only(client: &Client, table: &str) -> Result<()> {
        #[derive(Debug, serde::Serialize, serde::Deserialize)]
        struct Any(BTreeMap<String, serde_json::Value>);
        impl Entity for Any {
            fn key(&self) -> Result<Key> {
                Key::new("ANY", "1")
            }
        }
        let adapter = || Dynamo::new(client.clone(), table);
        let text = Repository::new(adapter());
        let typed = Repository::new(adapter().with_typed_attributes());
        let deep = (0..40).fold(serde_json::json!(1), |v, _| serde_json::json!([v]));
        let long = serde_json::json!(vec![true; 100_000]);
        for (value, writes, other) in [(deep, &text, &typed), (long, &typed, &text)] {
            let any = Any([("v".to_owned(), value)].into());
            writes.create(&any).await?;
            let row = other.get(&any.key()?).await?.unwrap();
            assert_eq!(row.value.0, any.0);
            let replaced = other.replace(&row).await;
            assert!(matches!(replaced, Err(Error::Unstorable { .. })));
            other.delete(&row).await?;
        }
        Ok(())
    }
    /// The size that Keyloom counts is the size that DynamoDB Local counts, also for numbers.
    async fn fills_the_item(client: &Client, table: &str) -> Result<()> {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Full {
            id: String,
            numbers: Vec<f64>,
            nested: BTreeMap<String, Vec<Option<bool>>>,
            pad: String,
        }
        impl Entity for Full {
            fn key(&self) -> Result<Key> {
                Key::new("FULL", &self.id)
            }
        }
        let shapes = [
            1.0,
            12.0,
            0.1,
            1.23,
            -123.456,
            1e100,
            1.5e-129,
            0.1 + 0.2,
            1e15 + 0.3,
        ];
        let numbers = (0..27_000).map(|i| shapes[i % shapes.len()] * f64::from(i as u32 % 7));
        let full = |pad: usize| Full {
            id: format!("{pad:06}"),
            numbers: numbers.clone().collect(),
            nested: [("a".into(), vec![None, Some(true)]), ("b".into(), vec![])].into(),
            pad: "x".repeat(pad),
        };
        let typed = Dynamo::new(client.clone(), table).with_typed_attributes();
        let repo = Repository::new(typed);
        let (mut fits, mut too_long) = (0, 400 << 10);
        repo.create(&full(fits)).await?;
        while too_long - fits > 1 {
            let pad = (fits + too_long) / 2;
            match repo.create(&full(pad)).await {
                Ok(()) => fits = pad,
                Err(Error::Unstorable { .. }) => too_long = pad,
                Err(e) => return Err(e),
            }
        }
        assert!(fits > 1000, "{fits}");
        // One more byte is too much for the database as well.
        let key = |v: String| Av::S(v);
        let request = client.get_item().table_name(table);
        let request = request.key("pk", key("FULL".into()));
        let request = request.key("id", key(format!("{fits:06}")));
        let mut item = request.send().await.map_err(Error::storage)?.item.unwrap();
        let put = |item| {
            client
                .put_item()
                .table_name(table)
                .set_item(Some(item))
                .send()
        };
        put(item.clone()).await.map_err(Error::storage)?;
        let Some(Av::S(rev)) = item.get_mut("rev") else {
            panic!("no rev");
        };
        rev.push('x');
        assert!(put(item).await.is_err());
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires DynamoDB Local at 127.0.0.1:18000"]
    async fn synthetic_contract() -> Result<()> {
        exercise(Layout::Synthetic, 1).await?;
        exercise(Layout::Synthetic, 8).await
    }
    #[tokio::test]
    #[ignore = "requires DynamoDB Local >=3.3.0 at 127.0.0.1:18000"]
    async fn native_contract() -> Result<()> {
        exercise(Layout::Native, 1).await?;
        exercise(Layout::Native, 8).await
    }
    #[tokio::test]
    async fn cannot_overwrite_metadata() {
        let db = Dynamo::new(local_client(), "unused")
            .with_projection(|_: &Match| Ok(vec![("pk", "other".into())]));
        assert!(matches!(
            Repository::new(db).create(&sample()).await,
            Err(Error::InvalidKey)
        ));
    }
}

#[tokio::test]
async fn independent_events_spread_even_for_one_match() -> Result<()> {
    let repo = Repository::new(Memory::default());
    let shards = Shards::new(8)?;
    let paths = shards.for_read("MATCH#M-1042")?;
    let mut seen = std::collections::HashSet::new();
    for n in 0..512 {
        let event = model::ScoreEvent {
            event_id: format!("E-{n}"),
            match_id: "M-1042".into(),
            delta: 1,
        };
        let path = event.by_match(shards)?[0].1.clone();
        assert!(paths.contains(&path));
        seen.insert(path);
        repo.create(&event).await?;
        assert!(matches!(repo.create(&event).await, Err(Error::Conflict)));
    }
    assert_eq!(seen.len(), 8);
    Ok(())
}

#[tokio::test]
async fn corrupted_identity_does_not_escape_repository() -> Result<()> {
    let memory = Memory::default();
    let wrong = Key::new("other", "MATCH")?;
    memory.write(&wrong, &sample(), None).await?;
    let repo = Repository::<Match, _>::new(memory);
    assert!(matches!(repo.get(&wrong).await, Err(Error::KeyMismatch)));
    Ok(())
}

/// Runs `check` on a new table.
#[cfg(feature = "oracle-nosql")]
async fn with_oracle_table(
    check: impl AsyncFnOnce(oracle_nosql_rust_sdk::Handle, &str) -> Result<()>,
) -> Result<()> {
    use oracle_nosql_rust_sdk::{HandleBuilder, HandleMode, TableRequest};
    // Floci emulates the cloud API, which the SDK reaches locally through Cloudsim mode.
    let mode = if use_floci() {
        HandleMode::Cloudsim
    } else {
        HandleMode::Onprem
    };
    let handle = HandleBuilder::new()
        .mode(mode)
        .map_err(Error::storage)?
        .endpoint(local_endpoint(
            "http://127.0.0.1:18081",
            "http://127.0.0.1:4599",
        ))
        .map_err(Error::storage)?
        .build()
        .await
        .map_err(Error::storage)?;
    let table = format!("ep{}", uuid::Uuid::new_v4().simple());
    let ddl = format!(
        "CREATE TABLE {table} (pk STRING, id STRING, payload STRING, PRIMARY KEY (SHARD(pk), id))"
    );
    TableRequest::new(&table)
        .statement(&ddl)
        .execute(&handle)
        .await
        .map_err(Error::storage)?
        .wait_for_completion_ms(&handle, 30000, 300)
        .await
        .map_err(Error::storage)?;
    let result = check(handle.clone(), &table).await;
    TableRequest::new(&table)
        .statement(&format!("DROP TABLE {table}"))
        .execute(&handle)
        .await
        .map_err(Error::storage)?
        .wait_for_completion_ms(&handle, 30000, 300)
        .await
        .map_err(Error::storage)?;
    result
}

#[cfg(feature = "oracle-nosql")]
#[tokio::test]
#[ignore = "requires local Oracle NoSQL HTTP proxy at 127.0.0.1:18081"]
async fn oracle_local_contract() -> Result<()> {
    use keyloom::oracle::{
        NosqlDatabase,
        nosql::{OracleConnection, OracleNosql},
    };
    with_oracle_table(async |handle, table| {
        let adapter = OracleNosql::new(handle.clone(), table);
        local_contract(&Repository::new(adapter)).await?;
        mapped::<NosqlDatabase>(OracleConnection::new(handle), table).await
    })
    .await
}

#[cfg(feature = "oracle-nosql")]
#[tokio::test]
#[ignore = "requires local Oracle NoSQL HTTP proxy at 127.0.0.1:18081"]
async fn oracle_key_limit() -> Result<()> {
    use keyloom::{Limits, oracle::nosql::*};
    /// The id is `MATCH`, so the partition has the other bytes.
    fn with_key_of(bytes: usize) -> Match {
        let match_id = "x".repeat(bytes - "MATCH".len());
        Match {
            match_id,
            ..sample()
        }
    }
    fn is_refused(result: Result<()>) -> bool {
        matches!(result, Err(Error::Unstorable { path, .. }) if path == "the key")
    }
    with_oracle_table(async |handle, table| {
        let adapter = || OracleNosql::new(handle.clone(), table);
        let default = Repository::new(adapter());
        let higher = Limits::TEXT.with_max_key_bytes(65);
        let higher = Repository::new(adapter().with_limits(higher));
        // Without a word about limits, a `Database` has those of the cloud service.
        let names = TableNames::as_declared().exact::<Match>(table);
        let connection = OracleConnection::new(handle.clone());
        let cloud = Database::<keyloom::oracle::NosqlDatabase>::new(connection, names);
        let cloud = cloud.repository_here::<Match>().await?;
        // It passes the limits of its connection on.
        let connection = OracleConnection::new(handle.clone()).with_limits(Limits::TEXT);
        let names = TableNames::as_declared().exact::<Match>(table);
        let unlimited = Database::<keyloom::oracle::NosqlDatabase>::new(connection, names);
        let unlimited = unlimited.repository_here::<Match>().await?;
        for (repo, fits, too_long) in [
            (&default, 64, Some(65)),
            (&cloud, 63, Some(65)),
            (&higher, 65, Some(66)),
            // The longest partition that a `Key` allows.
            (&unlimited, 133, None),
        ] {
            let game = with_key_of(fits);
            repo.create(&game).await?;
            let row = repo.get(&game.key()?).await?.unwrap();
            assert_eq!(row.value, game);
            repo.replace(&row).await?;
            if let Some(bytes) = too_long {
                let game = with_key_of(bytes);
                assert!(is_refused(repo.create(&game).await), "{bytes}");
                assert!(repo.get(&game.key()?).await?.is_none());
            }
        }
        // A record with a longer key can still be read and deleted, but not written.
        let k = with_key_of(65).key()?;
        let mut row = default.get(&k).await?.unwrap();
        row.value.score += 1;
        assert!(is_refused(default.replace(&row).await));
        let row = default.get(&k).await?.unwrap();
        assert_eq!(row.value, with_key_of(65));
        default.delete(&row).await?;
        assert!(default.get(&k).await?.is_none());
        Ok(())
    })
    .await
}

#[cfg(feature = "cosmos-emulator")]
#[tokio::test]
#[ignore = "requires Azure Cosmos DB Linux emulator vNext at localhost:8081"]
async fn cosmos_local_contract() -> Result<()> {
    use azure_data_cosmos::{
        AccountEndpoint, AccountReference, CosmosClient, RoutingStrategy,
        models::ContainerProperties, options::BinaryEncodingOptions,
    };
    let endpoint: AccountEndpoint =
        local_endpoint("http://localhost:8081", "http://localhost:4577")
            .parse()
            .map_err(Error::storage)?;
    // Microsoft's public local emulator key. No cloud account is used.
    let account=AccountReference::with_authentication_key(endpoint,azure_core::credentials::Secret::from(
        "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==".to_owned()));
    let client = CosmosClient::builder()
        .with_binary_encoding_options(BinaryEncodingOptions::new().with_enabled(false))
        .build(account, RoutingStrategy::ProximityTo("West US".into()))
        .await
        .map_err(Error::storage)?;
    let name = format!("ep{}", uuid::Uuid::new_v4().simple());
    client
        .create_database(&name, None)
        .await
        .map_err(Error::storage)?;
    let db = client.database_client(&name);
    let result = async {
        db.create_container(ContainerProperties::new("matches", "/pk".into()), None)
            .await
            .map_err(Error::storage)?;
        let container = db
            .container_client("matches", None)
            .await
            .map_err(Error::storage)?;
        local_contract(&Repository::new(keyloom::azure::cosmos::Cosmos(container))).await?;
        let db = client.database_client(&name);
        mapped::<keyloom::azure::CosmosNoSql>(db, "matches").await?;
        // Only this SDK looks for the table when the entity is opened.
        let names = TableNames::affixed("missing_", "");
        let db = Database::<keyloom::azure::CosmosNoSql>::new(client.database_client(&name), names);
        let missing = db.repository_dyn::<Match>().await;
        assert!(matches!(missing, Err(Error::Storage(_))));
        Ok(())
    }
    .await;
    db.delete(None).await.map_err(Error::storage)?;
    result
}
