use super::model::{Match, sample};
use keyloom::{Backend, Entity, Error, Repository, Result};

pub async fn contract<B: Backend<Match>>(repo: &Repository<Match, B>) -> Result<()> {
    let mut game = sample();
    game.match_id = format!("ep-{}", uuid::Uuid::new_v4().simple());
    eprintln!("probe {}", game.match_id);
    let k = game.key()?;
    assert!(repo.get(&k).await?.is_none());
    let (a, b) = tokio::join!(repo.create(&game), repo.create(&game));
    assert!(
        matches!(
            (&a, &b),
            (Ok(()), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(()))
        ),
        "{a:?}, {b:?}"
    );
    let mut first = repo.get(&k).await?.unwrap();
    let mut second = repo.get(&k).await?.unwrap();
    assert_eq!(first.value, game);
    first.value.score = 1;
    second.value.score = 2;
    let (a, b) = tokio::join!(repo.replace(&first), repo.replace(&second));
    let expected = match (&a, &b) {
        (Ok(()), Err(Error::Conflict)) => 1,
        (Err(Error::Conflict), Ok(())) => 2,
        _ => panic!("expected one successful writer, got {a:?}, {b:?}"),
    };
    assert!(matches!(repo.delete(&first).await, Err(Error::Conflict)));
    let mut fresh = repo.get(&k).await?.unwrap();
    assert_eq!(fresh.value.score, expected);
    fresh.value.match_id.push('x');
    assert!(matches!(
        repo.replace(&fresh).await,
        Err(Error::KeyMismatch)
    ));
    assert!(matches!(repo.delete(&fresh).await, Err(Error::KeyMismatch)));
    fresh.value.match_id.pop();
    // A replace that changes nothing must still use up the token.
    repo.replace(&fresh).await?;
    assert!(matches!(repo.replace(&fresh).await, Err(Error::Conflict)));
    let fresh = repo.get(&k).await?.unwrap();
    repo.delete(&fresh).await?;
    assert!(repo.get(&k).await?.is_none());
    assert!(matches!(repo.replace(&fresh).await, Err(Error::Conflict)));
    repo.create(&game).await?;
    // Delete and recreate must not make stale tokens valid again.
    assert!(matches!(repo.delete(&fresh).await, Err(Error::Conflict)));
    let last = repo.get(&k).await?.unwrap();
    repo.delete(&last).await?;
    // A version counter that starts again at one would accept this token.
    repo.create(&game).await?;
    assert!(matches!(repo.delete(&last).await, Err(Error::Conflict)));
    let last = repo.get(&k).await?.unwrap();
    repo.delete(&last).await
}
