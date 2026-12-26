use keyloom::{
    Entity, Key, Mapped, Result, aws,
    keys::{Shards, composite},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Group {
    pub tournament: String,
    pub region: String,
    pub round: String,
    pub bracket: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Match {
    pub match_id: String,
    pub group: Group,
    pub score: u32,
}
impl Entity for Match {
    fn key(&self) -> Result<Key> {
        // Globally unique immutable match ID. Keep mutable fields out of the primary key.
        Key::new(&self.match_id, "MATCH")
    }
}
impl Mapped for Match {
    const TABLE: &'static str = "matches";
    type Service = aws::DynamoDb;
    /// The synthetic layout with one shard.
    fn index_attributes(&self) -> Result<Fields> {
        let layout = Layout::Synthetic;
        let shards = Shards::new(1)?;
        Index { layout, shards }.project(self)
    }
}
pub fn sample() -> Match {
    Match {
        match_id: "M-1042".into(),
        score: 0,
        group: Group {
            tournament: "WINTER2024".into(),
            region: "NA-EAST".into(),
            round: "SEMIFINALS".into(),
            bracket: "UPPER".into(),
        },
    }
}

pub use keyloom::mapping::Attributes as Fields;
#[derive(Clone, Copy)]
pub enum Layout {
    Synthetic,
    Native,
}
#[derive(Clone, Copy)]
pub struct Index {
    pub layout: Layout,
    pub shards: Shards,
}
impl Index {
    // One definition of the key components serves both the write path and all read partitions.
    fn fields(self, g: &Group, bucket: u8) -> Result<Fields> {
        let pk = [
            ("TOURNAMENT", g.tournament.as_str()),
            ("REGION", g.region.as_str()),
        ];
        let sk = [("ROUND", g.round.as_str()), ("BRACKET", g.bracket.as_str())];
        match self.layout {
            Layout::Synthetic => {
                let base = composite(&pk)?;
                let p = self.shards.partition(&base, bucket)?;
                Ok(vec![("gsi1pk", p), ("gsi1sk", composite(&sk)?)])
            }
            Layout::Native => {
                // Validate each pair independently. DynamoDB hashes native attributes.
                Key::new(&g.tournament, &g.region)?;
                Key::new(&g.round, &g.bracket)?;
                let mut fields = vec![
                    ("tournamentId", g.tournament.clone()),
                    ("region", g.region.clone()),
                ];
                if self.shards.count() > 1 {
                    fields.push(("bucket", format!("{bucket:02}")))
                }
                fields.extend([("round", g.round.clone()), ("bracket", g.bracket.clone())]);
                Ok(fields)
            }
        }
    }
    pub fn project(self, m: &Match) -> Result<Fields> {
        self.fields(&m.group, self.shards.bucket(&m.match_id)?)
    }
    pub fn queries(self, g: &Group) -> Result<Vec<Fields>> {
        (0..self.shards.count())
            .map(|b| self.fields(g, b))
            .collect()
    }

    /// One SDK paginator per shard. Callers control concurrency and response budgets.
    #[cfg(feature = "dynamodb")]
    pub fn requests(
        self,
        db: &keyloom::aws::dynamodb::Dynamo<Match>,
        group: &Group,
    ) -> Result<Vec<aws_sdk_dynamodb::operation::query::builders::QueryFluentBuilder>> {
        use aws_sdk_dynamodb::types::AttributeValue;
        Ok(self
            .queries(group)?
            .into_iter()
            .map(|fields| {
                let mut request = db.query_index("ByTournament");
                let mut conditions = Vec::new();
                for (name, value) in fields {
                    let attr = format!("#{name}");
                    let param = format!(":{name}");
                    conditions.push(format!("{attr} = {param}"));
                    request = request
                        .expression_attribute_names(attr, name)
                        .expression_attribute_values(param, AttributeValue::S(value));
                }
                request.key_condition_expression(conditions.join(" AND "))
            })
            .collect())
    }
}

/// Alternative for a stream of independent events addressed to one popular match.
/// The producer must keep each globally unique event_id stable across retries.
#[derive(Debug, Serialize, Deserialize)]
pub struct ScoreEvent {
    pub event_id: String,
    pub match_id: String,
    pub delta: i32,
}
impl Entity for ScoreEvent {
    fn key(&self) -> Result<Key> {
        Key::new(&self.event_id, "EVENT")
    }
}
impl ScoreEvent {
    pub fn by_match(&self, shards: Shards) -> Result<Fields> {
        let base = composite(&[("MATCH", &self.match_id)])?;
        Ok(vec![
            ("gsi1pk", shards.for_write(&base, &self.event_id)?),
            ("gsi1sk", composite(&[("EVENT", &self.event_id)])?),
        ])
    }
}
