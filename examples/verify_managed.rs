//! Opt-in point contract. Uses existing, dedicated non-production resources only.
#[path = "tournament/model.rs"]
pub mod model;
#[path = "../tests/support/mod.rs"]
mod support;

use keyloom::{Backend, Repository};
use std::{env, time::Duration};
use support::contract;

type Check<T> = Result<T, Box<dyn std::error::Error>>;
fn required(name: &str) -> Check<String> {
    env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Missing {name}").into())
}
async fn run<B: Backend<model::Match>>(adapter: B) -> Check<()> {
    contract(&Repository::new(adapter)).await?;
    Ok(())
}
async fn check(provider: &str) -> Check<()> {
    let target = required("EP_TEST_RESOURCE")?;
    if !target.starts_with("ep_test_")
        || target.len() <= 8
        || !target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("Use a dedicated ep_test_ resource with an alphanumeric suffix".into());
    }
    if required("EP_CONFIRM")? != format!("{provider}/{target}") {
        return Err("EP_CONFIRM must match provider/resource".into());
    }
    match provider {
        "aws" => {
            use aws_sdk_dynamodb::{
                Client, Config,
                config::{BehaviorVersion, Credentials, Region},
            };
            let creds = Credentials::new(
                required("AWS_ACCESS_KEY_ID")?,
                required("AWS_SECRET_ACCESS_KEY")?,
                Some(required("AWS_SESSION_TOKEN")?),
                None,
                "temporary-session",
            );
            let config = Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .credentials_provider(creds)
                .region(Region::new(required("AWS_REGION")?))
                .build();
            run(keyloom::aws::dynamodb::Dynamo::new(
                Client::from_conf(config),
                target,
            ))
            .await
        }
        "azure" => {
            use azure_data_cosmos::{
                AccountEndpoint, AccountReference, CosmosClient, RoutingStrategy,
            };
            let name = required("EP_AZURE_ACCOUNT")?;
            if !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            {
                return Err("Invalid public Azure account name".into());
            }
            let endpoint: AccountEndpoint =
                format!("https://{name}.documents.azure.com:443/").parse()?;
            let account = AccountReference::with_authentication_key(
                endpoint,
                azure_core::credentials::Secret::from(required("EP_AZURE_KEY")?),
            );
            let client = CosmosClient::builder()
                .build(
                    account,
                    RoutingStrategy::ProximityTo(required("EP_AZURE_REGION")?.into()),
                )
                .await?;
            let container = client
                .database_client(&required("EP_DATABASE")?)
                .container_client(&target, None)
                .await?;
            run(keyloom::azure::cosmos::Cosmos(container)).await
        }
        "gcp-firestore" => {
            use gcloud_sdk::{GoogleApi, google::firestore::v1::firestore_client::FirestoreClient};
            required("GOOGLE_APPLICATION_CREDENTIALS")?;
            let database = format!(
                "projects/{}/databases/{}",
                required("EP_GCP_PROJECT")?,
                required("EP_DATABASE")?
            );
            let client = GoogleApi::from_function(
                FirestoreClient::new,
                "https://firestore.googleapis.com",
                Some(database.clone()),
            )
            .await?;
            run(keyloom::gcp::firestore::Firestore::new(
                client, database, target,
            ))
            .await
        }
        "gcp-bigtable" => {
            // The client connects to an emulator when this is set.
            if env::var_os("BIGTABLE_EMULATOR_HOST").is_some() {
                return Err("Unset BIGTABLE_EMULATOR_HOST".into());
            }
            required("GOOGLE_APPLICATION_CREDENTIALS")?;
            let connection = bigtable_rs::bigtable::BigTableConnection::managed(
                &required("EP_GCP_PROJECT")?,
                &required("EP_GCP_INSTANCE")?,
            )
            .timeout(Duration::from_secs(30))
            .build()
            .await?;
            run(keyloom::gcp::bigtable::Bigtable::new(
                connection.client(),
                &target,
                required("EP_GCP_FAMILY")?,
                required("EP_GCP_APP_PROFILE")?,
            ))
            .await
        }
        "oci" => {
            let handle = oracle_nosql_rust_sdk::HandleBuilder::new()
                .cloud_region(&required("EP_OCI_REGION")?)?
                .cloud_auth_from_file_with_profile(
                    &required("EP_OCI_CONFIG")?,
                    &required("EP_OCI_PROFILE")?,
                )?
                .compartment_id(&required("EP_OCI_COMPARTMENT")?)?
                .build()
                .await?;
            run(keyloom::oracle::nosql::OracleNosql {
                handle,
                table: target,
            })
            .await
        }
        "tencent" => {
            use mongodb::options::{ClientOptions, Tls, WriteConcern};
            let mut opts = ClientOptions::parse(required("EP_MONGO_URI")?)
                .await
                .map_err(|_| "Invalid MongoDB connection settings")?;
            if !matches!(&opts.tls,Some(Tls::Enabled(t)) if t.allow_invalid_certificates!=Some(true))
            {
                return Err("Verified TLS is required".into());
            }
            opts.write_concern = Some(WriteConcern::majority());
            let client = mongodb::Client::with_options(opts)
                .map_err(|_| "Failed to build MongoDB client")?;
            let collection = client
                .database(&required("EP_DATABASE")?)
                .collection(&target);
            run(keyloom::mongo::Mongo(collection)).await
        }
        _ => Err("Expected aws, azure, gcp-firestore, gcp-bigtable, oci or tencent".into()),
    }
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    let provider = env::args().nth(1).unwrap_or_default();
    match tokio::time::timeout(Duration::from_secs(120), check(&provider)).await {
        Ok(Ok(())) => {
            println!("PASS {provider} single-item contract only");
            std::process::ExitCode::SUCCESS
        }
        outcome => {
            match outcome {
                Err(_) => eprintln!("TIMEOUT. Inspect the probe ID for a possible partial write."),
                Ok(Err(e)) => eprintln!("INCOMPLETE OR FAILED. {e}"),
                _ => unreachable!(),
            }
            std::process::ExitCode::FAILURE
        }
    }
}
