//! Bigtable. Give each entity type its own column family.
//!
//! Conditional writes need an app profile with single-cluster routing and single-row
//! transactions. Send every read and write of a table to the same cluster.
use crate::{
    Backend, Connect, Entity, Error, Key, Mapped, Result, Service,
    gcp::CloudBigtable,
    marshal::{JsonText, Marshaler},
    nonce,
};
use bigtable_rs::{
    bigtable::{BigTable, RoutingMetadata, read_rows::decode_read_rows_response_to_vec},
    google::bigtable::v2::{
        CheckAndMutateRowRequest, ColumnRange, Mutation, ReadRowsRequest, RowFilter, RowSet,
        ValueRange,
        column_range::{EndQualifier, StartQualifier},
        mutation::{DeleteFromFamily, Mutation as Change, SetCell},
        row_filter::{Chain, Filter},
        value_range::{EndValue, StartValue},
    },
};
#[cfg(feature = "bigtable-emulator")]
use gcloud_sdk as _; // The tests create tables with it.
use tonic::Request;

const PAYLOAD: &[u8] = b"payload";
const REV: &[u8] = b"rev";
/// A cell can hold 100 MB. The client's default of 4 MB would accept writes it cannot read back.
const MAX_RESPONSE: usize = 128 << 20;

const CODEC: JsonText = JsonText(CloudBigtable::LIMITS);
pub struct Bigtable {
    client: BigTable,
    table: String,
    family: String,
    app_profile: String,
}

/// Readable, so a prefix scan over `partition#` works. Sequential partitions share a node.
fn row_key(k: &Key) -> Vec<u8> {
    format!("{}#{}", k.partition(), k.id()).into_bytes()
}
fn chain(filters: impl IntoIterator<Item = Filter>) -> Option<RowFilter> {
    let filter = |f| RowFilter { filter: Some(f) };
    Some(filter(Filter::Chain(Chain {
        filters: filters.into_iter().map(filter).collect(),
    })))
}

impl Bigtable {
    pub fn new(
        mut client: BigTable,
        table: &str,
        family: impl Into<String>,
        app_profile: impl Into<String>,
    ) -> Self {
        client.configure_inner_client(|c| c.max_decoding_message_size(MAX_RESPONSE));
        Self {
            table: client.get_full_table_name(table),
            client,
            family: family.into(),
            app_profile: app_profile.into(),
        }
    }
    /// Every cell of the family. A regex filter would read `.` in a family name as a wildcard.
    fn owned(&self) -> Filter {
        Filter::ColumnRangeFilter(ColumnRange {
            family_name: self.family.clone(),
            start_qualifier: None,
            end_qualifier: None,
        })
    }
    /// Matches when the newest rev is `v`. Every write clears the family, so older versions should
    /// not exist. If one does, the limit stops it from matching.
    fn current(&self, v: &str) -> Option<RowFilter> {
        chain([
            Filter::ColumnRangeFilter(ColumnRange {
                family_name: self.family.clone(),
                start_qualifier: Some(StartQualifier::StartQualifierClosed(REV.into())),
                end_qualifier: Some(EndQualifier::EndQualifierClosed(REV.into())),
            }),
            Filter::CellsPerColumnLimitFilter(1),
            Filter::ValueRangeFilter(ValueRange {
                start_value: Some(StartValue::StartValueClosed(v.into())),
                end_value: Some(EndValue::EndValueClosed(v.into())),
            }),
        ])
    }
    fn clear(&self) -> Mutation {
        Mutation {
            mutation: Some(Change::DeleteFromFamily(DeleteFromFamily {
                family_name: self.family.clone(),
            })),
        }
    }
    fn set(&self, column: &[u8], value: Vec<u8>) -> Mutation {
        Mutation {
            mutation: Some(Change::SetCell(SetCell {
                family_name: self.family.clone(),
                column_qualifier: column.into(),
                timestamp_micros: -1, // Server time.
                value,
            })),
        }
    }
    /// Returns whether the predicate matched. Only this answer decides a conflict. An RPC error
    /// says nothing about the write, and this client sends each request once.
    async fn check_and_mutate(
        &self,
        k: &Key,
        predicate_filter: Option<RowFilter>,
        true_mutations: Vec<Mutation>,
        false_mutations: Vec<Mutation>,
    ) -> Result<bool> {
        let response = self
            .client
            .clone()
            .check_and_mutate_row(CheckAndMutateRowRequest {
                table_name: self.table.clone(),
                app_profile_id: self.app_profile.clone(),
                row_key: row_key(k),
                predicate_filter,
                true_mutations,
                false_mutations,
                ..Default::default()
            })
            .await
            .map_err(Error::storage)?;
        Ok(response.predicate_matched)
    }
}

impl<T: Entity> Backend<T> for Bigtable {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(T, String)>> {
        let request = ReadRowsRequest {
            table_name: self.table.clone(),
            app_profile_id: self.app_profile.clone(),
            rows: Some(RowSet {
                row_keys: vec![row_key(k)],
                row_ranges: vec![],
            }),
            filter: chain([self.owned(), Filter::CellsPerColumnLimitFilter(1)]),
            rows_limit: 1,
            ..Default::default()
        };
        let route = request.get_routing_header().parse();
        let mut request = Request::new(request);
        request
            .metadata_mut()
            .insert("x-goog-request-params", route.map_err(Error::storage)?);
        // The service may split a large row over several messages. `BigTable::read_rows` decodes
        // each message alone and fails on such a row, so collect the chunks first.
        let mut messages = self
            .client
            .clone()
            .get_client()
            .read_rows(request)
            .await
            .map_err(Error::storage)?
            .into_inner();
        let mut chunks = vec![];
        while let Some(m) = messages.message().await.map_err(Error::storage)? {
            chunks.extend(m.chunks);
        }
        let Some(row) = decode_read_rows_response_to_vec(chunks).into_iter().next() else {
            return Ok(None);
        };
        let (_, cells) = row.map_err(Error::storage)?;
        let (mut body, mut rev) = (None, None);
        for cell in cells {
            match cell.qualifier.as_slice() {
                PAYLOAD => body = Some(cell.value),
                REV => rev = String::from_utf8(cell.value).ok(),
                _ => {}
            }
        }
        let (body, rev) = body.zip(rev).ok_or(Error::Corrupt)?;
        let body = String::from_utf8(body).map_err(|e| Error::Json(serde::de::Error::custom(e)))?;
        Ok(Some((CODEC.unmarshal(body)?, rev)))
    }
    async fn write(&self, k: &Key, t: &T, expected: Option<&String>) -> Result<String> {
        let version = nonce();
        let payload = self.set(PAYLOAD, CODEC.marshal(t)?.into_bytes());
        let rev = self.set(REV, version.clone().into_bytes());
        let written = match expected {
            None => {
                let exists = chain([self.owned(), Filter::CellsPerRowLimitFilter(1)]);
                !self
                    .check_and_mutate(k, exists, vec![], vec![payload, rev])
                    .await?
            }
            Some(v) => {
                self.check_and_mutate(k, self.current(v), vec![self.clear(), payload, rev], vec![])
                    .await?
            }
        };
        written.then_some(version).ok_or(Error::Conflict)
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        self.check_and_mutate(k, self.current(v), vec![self.clear()], vec![])
            .await?
            .then_some(())
            .ok_or(Error::Conflict)
    }
}

/// The row key is a stored format. Changing it is a data migration.
#[test]
fn stored_row_key() {
    let k = Key::new("M-1042", "MATCH").unwrap();
    assert_eq!(row_key(&k), b"M-1042#MATCH");
}

/// One Bigtable instance, one column family and one app profile, for [`crate::Database`]. Entities
/// that share a table but not the family need one `Database` per family.
pub struct BigtableInstance {
    client: BigTable,
    family: String,
    app_profile: String,
}
impl BigtableInstance {
    pub fn new(
        client: BigTable,
        family: impl Into<String>,
        app_profile: impl Into<String>,
    ) -> Self {
        Self {
            client,
            family: family.into(),
            app_profile: app_profile.into(),
        }
    }
}
impl Connect for CloudBigtable {
    type Connection = BigtableInstance;
    type Adapter<T: Mapped> = Bigtable;
    async fn open<T: Mapped>(i: &BigtableInstance, table: &str) -> Result<Bigtable> {
        let client = i.client.clone();
        Ok(Bigtable::new(client, table, &i.family, &i.app_profile))
    }
}
