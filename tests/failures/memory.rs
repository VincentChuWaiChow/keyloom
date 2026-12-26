use crate::{
    Unencodable,
    model::{Match, sample},
};
use keyloom::{Backend, Entity, Error, Key, Memory, Repository, Result};
use serde::{Deserialize, Serialize};

/// Same key as `sample()`, but a payload that is not a `Match`.
#[derive(Serialize, Deserialize)]
struct Other {
    match_id: String,
}
impl Entity for Other {
    fn key(&self) -> Result<Key> {
        Key::new(&self.match_id, "MATCH")
    }
}

#[tokio::test]
async fn payload_of_another_shape_is_a_json_error() -> Result<()> {
    let memory = Memory::default();
    let row = Other {
        match_id: sample().match_id,
    };
    memory.write(&row.key()?, &row, None).await?;
    let repo = Repository::<Match, _>::new(memory);
    assert!(matches!(repo.get(&row.key()?).await, Err(Error::Json(_))));
    Ok(())
}

#[tokio::test]
async fn changed_or_invalid_key_changes_nothing() -> Result<()> {
    let repo = Repository::new(Memory::default());
    repo.create(&sample()).await?;
    let mut row = repo.get(&sample().key()?).await?.unwrap();
    row.value.score = 1;
    row.value.match_id = "M-2".into();
    for result in [repo.replace(&row).await, repo.delete(&row).await] {
        assert!(matches!(result, Err(Error::KeyMismatch)), "{result:?}");
    }
    row.value.match_id = "M 2".into();
    for result in [
        repo.create(&row.value).await,
        repo.replace(&row).await,
        repo.delete(&row).await,
    ] {
        assert!(matches!(result, Err(Error::InvalidKey)), "{result:?}");
    }
    let row = repo.get(&sample().key()?).await?.unwrap();
    assert_eq!(row.value, sample());
    Ok(())
}

#[tokio::test]
async fn failed_encoding_stores_nothing() -> Result<()> {
    let repo = Repository::new(Memory::default());
    let value = Unencodable::new();
    assert!(matches!(
        repo.create(&value).await,
        Err(Error::Unstorable { .. })
    ));
    assert!(repo.get(&value.key()?).await?.is_none());
    Ok(())
}
