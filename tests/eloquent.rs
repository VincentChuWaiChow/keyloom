//! The combined methods (KL-13) against every short sequence of events on the in-memory store.
use keyloom::{Backend, Entity, Error, Key, Memory, Repository, Result, Snapshot};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::VecDeque,
    pin::pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
};

/// Neither `Clone` nor `Default`, because the methods must not need them.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Counter {
    id: String,
    n: u32,
}
impl Entity for Counter {
    fn key(&self) -> Result<Key> {
        Key::new(&self.id, "COUNTER")
    }
}
fn counter(n: u32) -> Counter {
    Counter { id: "c".into(), n }
}

/// What happens to one call of the backend.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Nothing,
    /// Another client adds 100 first, or creates the record with 100.
    RivalAdds,
    RivalDeletes,
    /// The database rejects a write that nobody else raced. A read is not affected.
    Rejected,
    /// The call fails and is not executed.
    RequestLost,
    /// The call is executed and fails.
    AnswerLost,
    /// The caller drops the call before it is executed.
    DroppedBefore,
    /// The caller drops the call after it was executed.
    DroppedAfter,
}
use Event::*;
const EVENTS: [Event; 8] = [
    Nothing,
    RivalAdds,
    RivalDeletes,
    Rejected,
    RequestLost,
    AnswerLost,
    DroppedBefore,
    DroppedAfter,
];

#[derive(Default)]
struct Log {
    events: VecDeque<Event>,
    reads: usize,
    writes: usize,
    /// The count before and after each write that this client stored.
    stored: Vec<(Option<u32>, u32)>,
    /// A call failed or was dropped. Nothing may follow it.
    ended: bool,
}

#[derive(Default)]
struct Scripted {
    db: Memory,
    log: Mutex<Log>,
}
impl Scripted {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap()
    }
    fn next(&self) -> Event {
        let mut log = self.log();
        assert!(!log.ended, "a call followed a failed one");
        log.events.pop_front().unwrap_or(Nothing)
    }
    async fn count(&self, k: &Key) -> Result<Option<u32>> {
        let row: Option<(Counter, _)> = self.db.read(k).await?;
        Ok(row.map(|row| row.0.n))
    }
    async fn before(&self, event: Event, k: &Key) -> Result<()> {
        let row: Option<(Counter, _)> = self.db.read(k).await?;
        match (event, row) {
            (RivalAdds, None) => drop(self.db.write(k, &counter(100), None).await?),
            (RivalAdds, Some((c, v))) => {
                self.db.write(k, &counter(c.n + 100), Some(&v)).await?;
            }
            (RivalDeletes, Some((_, v))) => Backend::<Counter>::remove(&self.db, k, &v).await?,
            (RequestLost, _) => return self.fail(),
            (DroppedBefore, _) => self.stop().await,
            _ => {}
        }
        Ok(())
    }
    async fn after(&self, event: Event) -> Result<()> {
        match event {
            AnswerLost => return self.fail(),
            DroppedAfter => self.stop().await,
            _ => {}
        }
        Ok(())
    }
    fn fail(&self) -> Result<()> {
        self.log().ended = true;
        Err(Error::storage(std::io::Error::other("scripted")))
    }
    async fn stop(&self) {
        self.log().ended = true;
        std::future::pending().await
    }
}
impl Backend<Counter> for Scripted {
    type Version = String;
    async fn read(&self, k: &Key) -> Result<Option<(Counter, String)>> {
        self.log().reads += 1;
        let event = self.next();
        self.before(event, k).await?;
        let row = self.db.read(k).await?;
        self.after(event).await?;
        Ok(row)
    }
    async fn write(&self, k: &Key, c: &Counter, expected: Option<&String>) -> Result<String> {
        self.log().writes += 1;
        let event = self.next();
        self.before(event, k).await?;
        if event == Rejected {
            return Err(Error::Conflict);
        }
        let before = self.count(k).await?;
        let version = self.db.write(k, c, expected).await?;
        self.log().stored.push((before, c.n));
        self.after(event).await?;
        Ok(version)
    }
    async fn remove(&self, k: &Key, v: &String) -> Result<()> {
        Backend::<Counter>::remove(&self.db, k, v).await
    }
}

type Repo = Repository<Counter, Scripted>;

/// Returns `None` if the script stopped the call, which drops it. The in-memory store never waits.
fn run<T>(call: impl Future<Output = T>) -> Option<T> {
    match pin!(call).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => Some(result),
        Poll::Pending => None,
    }
}
fn repo(start: Option<u32>, events: impl IntoIterator<Item = Event>) -> Repo {
    let repo = Repo::new(Scripted::default());
    if let Some(n) = start {
        run(repo.create(&counter(n))).unwrap().unwrap();
    }
    *repo.backend().log() = Log {
        events: events.into_iter().collect(),
        ..Default::default()
    };
    repo
}
fn count(repo: &Repo) -> Option<u32> {
    run(repo.backend().count(&counter(0).key().unwrap()))
        .unwrap()
        .unwrap()
}
/// Calls `check` with every sequence of `length` events, for a missing and an existing record.
fn every_sequence(length: u32, check: impl Fn(Option<u32>, &[Event])) {
    for number in 0..EVENTS.len().pow(length) {
        let digit = |place| EVENTS[number / EVENTS.len().pow(place) % EVENTS.len()];
        let events: Vec<_> = (0..length).map(digit).collect();
        for start in [None, Some(10)] {
            check(start, &events);
        }
    }
}

/// Checks what holds for every call, and returns the number of writes that this client stored.
fn check_log(repo: &Repo, start: Option<u32>, events: &[Event]) -> usize {
    let log = repo.backend().log();
    assert!(log.stored.len() <= 1, "{events:?}: stored twice");
    assert!(log.reads <= 8 && log.writes <= log.reads, "{events:?}");
    let used = &events[..events.len() - log.events.len()];
    let stored = log.stored.len();
    drop(log);
    if !used.contains(&RivalDeletes) {
        let rivals = used.iter().filter(|e| **e == RivalAdds).count() as u32;
        let own = repo
            .backend()
            .log()
            .stored
            .first()
            .map_or(0, |s| s.1 - s.0.unwrap_or(0));
        let total = start.unwrap_or(0) + 100 * rivals + own;
        assert_eq!(count(repo).unwrap_or(0), total, "{events:?}: lost update");
    }
    stored
}
/// The returned token must be the current one.
fn check_token(repo: &Repo, mut item: Snapshot<Counter, String>, events: &[Event]) {
    repo.backend().log().events.clear();
    for _ in 0..2 {
        assert!(run(repo.save(&mut item)).unwrap().is_ok(), "{events:?}");
    }
    repo.backend().log().events.push_back(RivalAdds);
    let late = run(repo.save(&mut item)).unwrap();
    assert!(matches!(late, Err(Error::Conflict)), "{events:?}");
}

#[test]
fn update_or_create_applies_the_change_once() {
    every_sequence(5, |start, events| {
        let repo = repo(start, events.iter().copied());
        let runs = Cell::new(0);
        let result = run(repo.update_or_create(counter(0), |c| {
            runs.set(runs.get() + 1);
            c.n += 1;
        }));
        let stored = check_log(&repo, start, events);
        let (writes, first) = {
            let log = repo.backend().log();
            (log.writes, log.stored.first().copied())
        };
        if let Some((before, after)) = first {
            assert_eq!(after, before.unwrap_or(0) + 1, "{events:?}");
        }
        assert!(writes != 1 || runs.get() == 1, "{events:?}");
        match result {
            Some(Ok(item)) => {
                assert_eq!(stored, 1, "{events:?}");
                let (before, after) = first.unwrap();
                assert_eq!(item.value, counter(after), "{events:?}");
                assert_eq!(item.was_recently_created(), before.is_none(), "{events:?}");
                check_token(&repo, item, events);
            }
            Some(Err(Error::Storage(_))) | None => assert!(repo.backend().log().ended),
            Some(Err(e)) => panic!("{events:?}: {e:?}"),
        }
    });
}

#[test]
fn first_or_create_never_changes_a_stored_record() {
    every_sequence(5, |start, events| {
        let repo = repo(start, events.iter().copied());
        let result = run(repo.first_or_create(counter(7)));
        let stored = check_log(&repo, start, events);
        assert!(repo.backend().log().stored.iter().all(|s| *s == (None, 7)));
        match result {
            Some(Ok(item)) => {
                assert_eq!(item.was_recently_created(), stored == 1, "{events:?}");
                assert_eq!(count(&repo), Some(item.value.n), "{events:?}");
                check_token(&repo, item, events);
            }
            Some(Err(Error::Storage(_))) | None => assert!(repo.backend().log().ended),
            Some(Err(e)) => panic!("{events:?}: {e:?}"),
        }
    });
}

#[test]
fn a_failed_save_leaves_the_snapshot_as_it_was() {
    every_sequence(3, |start, events| {
        let repo = repo(start, []);
        let mut item = run(repo.first_or_new(counter(0))).unwrap().unwrap();
        let found = item.value.n;
        for (i, event) in events.iter().enumerate() {
            let before = (item.exists(), item.was_recently_created());
            assert_eq!(before.0, start.is_some() || before.1);
            item.value.n = found + i as u32;
            *repo.backend().log() = Log {
                events: [*event].into(),
                ..Default::default()
            };
            let result = run(repo.save(&mut item));
            let log = repo.backend().log();
            assert_eq!((log.reads, log.writes), (0, 1), "{events:?}");
            let after = (item.exists(), item.was_recently_created());
            match result {
                Some(Ok(())) => {
                    assert_eq!(log.stored[0].1, item.value.n);
                    assert_eq!(after, (true, before.1 || !before.0), "{events:?}");
                }
                Some(Err(Error::Conflict)) => {
                    assert!(log.stored.is_empty());
                    assert_eq!(after, before, "{events:?}");
                }
                Some(Err(Error::Storage(_))) | None => {
                    assert!(log.ended);
                    assert_eq!(after, before, "{events:?}");
                }
                Some(Err(e)) => panic!("{events:?}: {e:?}"),
            }
        }
    });
}

#[test]
fn a_call_ends_after_eight_lost_rounds() {
    for start in [None, Some(10)] {
        for rejected in [7, 8] {
            // Each round is one read and one write. The rejection has no effect on a read.
            let script = || std::iter::repeat_n(Rejected, 2 * rejected);
            let check = |repo: Repo, result: Result<Snapshot<Counter, String>>| {
                let log = repo.backend().log();
                assert_eq!((log.reads, log.writes), (8, 8));
                assert_eq!(log.stored.len(), 8 - rejected);
                assert!(match result {
                    Ok(_) => rejected == 7,
                    Err(e) => rejected == 8 && matches!(e, Error::Conflict),
                });
            };
            let runs = Cell::new(0);
            let updated = repo(start, script());
            let result = run(updated.update_or_create(counter(0), |c| {
                runs.set(runs.get() + 1);
                c.n += 1;
            }));
            check(updated, result.unwrap());
            // The new entity keeps its change. A stored record is read again in every round.
            assert_eq!(runs.get(), if start.is_some() { 8 } else { 1 });
            if start.is_none() {
                let created = repo(start, script());
                let result = run(created.first_or_create(counter(0)));
                check(created, result.unwrap());
            }
        }
    }
}

#[test]
fn a_failed_read_is_not_a_missing_record() {
    let k = counter(0).key().unwrap();
    for start in [None, Some(10)] {
        for event in [RequestLost, AnswerLost] {
            let results = [
                run(repo(start, [event]).first_or_fail(&k)),
                run(repo(start, [event]).first_or_new(counter(0))),
                run(repo(start, [event]).first_or_create(counter(0))),
                run(repo(start, [event]).update_or_create(counter(0), |c| c.n += 1)),
            ];
            for result in results {
                assert!(matches!(result, Some(Err(Error::Storage(_)))));
            }
        }
    }
}

#[test]
fn a_change_cannot_move_the_record() {
    let expected = |id: &str, result: Result<()>| match result {
        Err(Error::KeyMismatch) => id == "other",
        Err(Error::InvalidKey) => id.is_empty(),
        _ => false,
    };
    for start in [None, Some(10)] {
        for id in ["other", ""] {
            let repo = repo(start, []);
            let updated = run(repo.update_or_create(counter(0), |c| c.id = id.into()));
            assert!(expected(id, updated.unwrap().map(drop)), "{id:?}");
            let mut item = run(repo.first_or_new(counter(0))).unwrap().unwrap();
            item.value.id = id.into();
            assert!(expected(id, run(repo.save(&mut item)).unwrap()), "{id:?}");
            assert_eq!(repo.backend().log().writes, 0);
        }
    }
}

/// The future can move between threads, also when the change borrows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_tasks_lose_no_update() {
    let repo = Arc::new(Repository::<Counter, _>::new(Memory::default()));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let repo = repo.clone();
        tasks.spawn(async move {
            let created = repo.first_or_create(counter(0)).await.unwrap();
            let step = String::from("+");
            for _ in 0..200 {
                let change = |c: &mut Counter| c.n += step.len() as u32;
                while let Err(e) = repo.update_or_create(counter(0), change).await {
                    assert!(matches!(e, Error::Conflict), "{e:?}");
                }
            }
            created.was_recently_created()
        });
    }
    let created = tasks.join_all().await;
    assert_eq!(created.iter().filter(|c| **c).count(), 1);
    let key = counter(0).key().unwrap();
    assert_eq!(repo.first_or_fail(&key).await.unwrap().value.n, 16 * 200);
}
