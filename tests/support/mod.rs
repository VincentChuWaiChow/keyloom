use super::model::{Match, sample};
use keyloom::{Backend, Entity, Error, Key, Repository, Result};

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
    // Delete and recreate must not make stale tokens valid again. `first` holds the token of the
    // first create, which a version counter that starts again would accept.
    assert!(matches!(repo.delete(&first).await, Err(Error::Conflict)));
    // An SDK that puts the id into a URL must not take these for path segments.
    let dots = [
        Key::new(&game.match_id, ".")?,
        Key::new(&game.match_id, "..")?,
    ];
    let db = repo.backend();
    for k in &dots {
        db.write(k, &game, None).await?;
    }
    for k in &dots {
        let (found, old) = db.read(k).await?.unwrap();
        assert_eq!(found, game);
        let last = db.write(k, &game, Some(&old)).await?;
        let stale = db.write(k, &game, Some(&old)).await;
        assert!(matches!(stale, Err(Error::Conflict)));
        assert!(matches!(db.remove(k, &old).await, Err(Error::Conflict)));
        db.remove(k, &last).await?;
        assert!(db.read(k).await?.is_none());
    }
    let last = repo.get(&k).await?.unwrap();
    repo.delete(&last).await?;
    combined(repo, game).await
}

/// The methods of KL-13. Uses only the given key and leaves no record under it.
async fn combined<B: Backend<Match>>(repo: &Repository<Match, B>, game: Match) -> Result<()> {
    let k = game.key()?;
    let db = repo.backend();
    // A write returns the token that the next write needs.
    let old = db.write(&k, &game, None).await?;
    let current = db.write(&k, &game, Some(&old)).await?;
    let stale = db.write(&k, &game, Some(&old)).await;
    assert!(matches!(stale, Err(Error::Conflict)));
    assert!(matches!(db.remove(&k, &old).await, Err(Error::Conflict)));
    db.remove(&k, &current).await?;

    assert!(matches!(repo.first_or_fail(&k).await, Err(Error::NotFound)));
    let mut item = repo.first_or_new(game.clone()).await?;
    assert_eq!(item.value, game);
    assert!(!item.exists() && !item.was_recently_created());
    assert!(matches!(repo.replace(&item).await, Err(Error::Conflict)));
    assert!(matches!(repo.delete(&item).await, Err(Error::Conflict)));
    assert!(repo.get(&k).await?.is_none());
    repo.save(&mut item).await?;
    assert!(item.exists() && item.was_recently_created());
    item.value.score = 1;
    repo.save(&mut item).await?;

    let mut other = game.clone();
    other.score = 9;
    let mut found = repo.first_or_new(other.clone()).await?;
    assert_eq!(found.value, item.value);
    assert!(found.exists() && !found.was_recently_created());
    found.value.score = 2;
    repo.save(&mut found).await?;
    assert!(!found.was_recently_created());
    // `item` lost to `found`. A failed save changes neither the record nor the snapshot.
    assert!(matches!(repo.save(&mut item).await, Err(Error::Conflict)));
    assert!(matches!(repo.save(&mut item).await, Err(Error::Conflict)));
    found.value.match_id.push('x');
    let renamed = repo.save(&mut found).await;
    assert!(matches!(renamed, Err(Error::KeyMismatch)));
    let kept = repo.first_or_create(other.clone()).await?;
    assert_eq!(kept.value.score, 2);
    assert!(!kept.was_recently_created());

    let renamed = repo
        .update_or_create(other.clone(), |m| m.match_id.push('x'))
        .await;
    assert!(matches!(renamed, Err(Error::KeyMismatch)));
    let mut updated = repo
        .update_or_create(other.clone(), |m| m.score += 1)
        .await?;
    assert_eq!(updated.value.score, 3);
    assert!(!updated.was_recently_created());
    repo.save(&mut updated).await?;
    assert_eq!(repo.first_or_fail(&k).await?.value, updated.value);
    repo.delete(&updated).await?;

    let renamed = repo
        .update_or_create(other.clone(), |m| m.match_id.push('x'))
        .await;
    assert!(matches!(renamed, Err(Error::KeyMismatch)));
    let inserted = repo.update_or_create(other, |m| m.score += 1).await?;
    assert_eq!(inserted.value.score, 10);
    assert!(inserted.was_recently_created());
    repo.delete(&inserted).await?;
    let created = repo.first_or_create(game).await?;
    assert!(created.exists() && created.was_recently_created());
    repo.delete(&created).await
}

/// `contract`, then eight clients at once on one key. Only for local databases.
#[allow(dead_code)] // The managed example runs `contract` alone.
pub async fn local_contract<B: Backend<Match>>(repo: &Repository<Match, B>) -> Result<()> {
    contract(repo).await?;
    let mut game = sample();
    game.match_id = format!("ep-{}", uuid::Uuid::new_v4().simple());
    for _ in 0..5 {
        let created = eight(|| repo.first_or_create(game.clone())).await;
        let mut creators = 0;
        for item in created {
            creators += u32::from(item?.was_recently_created());
        }
        assert_eq!(creators, 1);
        for item in eight(|| repo.update_or_create(game.clone(), |m| m.score += 1)).await {
            let item = item?;
            // The version must be the one that this call stored, not a later one.
            if item.value.score != game.score + 8 {
                assert!(matches!(repo.replace(&item).await, Err(Error::Conflict)));
            }
        }
        let last = repo.first_or_fail(&game.key()?).await?;
        assert_eq!(last.value.score, game.score + 8);
        repo.delete(&last).await?;
    }
    Ok(())
}

async fn eight<F: Future>(f: impl Fn() -> F) -> [F::Output; 8] {
    tokio::join!(f(), f(), f(), f(), f(), f(), f(), f()).into()
}
