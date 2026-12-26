# ADR-0004 · Retry a lost race inside Keyloom

**25 December 2026 · Implemented · No managed service tested**

## Context

[ADR-0001](Keyloom-ADR-0001.md) leaves every conflict to the caller, who has to read the record again and repeat the change. Most callers write the same loop for this, and a mistake in it applies a change twice or overwrites another client's work.

`first_or_create` and `update_or_create` of KL-13 exist to replace that loop. They have to retry by themselves.

## Decision

**Two methods retry after `Conflict`, and only after `Conflict`.** It means that nothing was stored, so the change can be applied again to a fresh read. `Storage` can mean that the write is stored, so it ends the call. All other methods still return a conflict to the caller.

**Eight rounds, without a wait.** If eight clients write one record at the same moment, one of them can lose at most seven rounds. The crate has no async runtime and cannot sleep. A caller that gets `Conflict` can wait and call again.

**`Backend::write` returns the new version.** Every database has it when the write succeeds. Reading it back could fail after the write, or return another client's version.

**The Firestore adapter reads the document after an aborted commit.** With as few as three clients that create one record, Google's emulator ends some commits with `ABORTED`. The adapter used to report that as `Storage`, so `first_or_create` failed. If the read shows that the condition of the commit no longer holds, another client was faster, and the adapter returns `Conflict`. If the condition still holds, the adapter sends the same commit again, at most five times in total.

This is safe only if an aborted commit was not stored. gRPC [uses the code](https://grpc.github.io/grpc/core/md_doc_statuscodes.html) for a transaction abort or a failed test-and-set, and Google's Node.js client also resends plain commits after it. Google's documentation does not say it outright. ADR-0003 still holds for every other code: a commit without a definite answer is never sent again.

## Alternatives

| Alternative | Why not |
|---|---|
| Report `ABORTED` as `Conflict` without a read | It works for the new methods. But `create` could then return `Conflict` although no record exists. |
| Send an aborted commit again without a read | With eight clients on the emulator, one commit used up all five attempts, and the test took about twice as long. |
| Read the record back after each write | See above. It also costs a request. |
| Retry inside `save` and `replace` | The caller made the edit, so a retry could only write the old edit over the newer record. |
| A setting for the number of rounds | Nobody has measured a need for it. |

## Consequences

- A change can run more than once. KL-13 says what it may do, and the `Fn` bound rejects closures that assign to captured variables.
- Two databases can report a conflict for a write that they stored. KL-13 names them. There, `update_or_create` can apply a change twice, where the caller of `replace` would have seen the conflict and decided.
- On a busy Firestore document, a commit can wait for a lock timeout before it is aborted. On the emulator this took about two seconds. The wait on managed Firestore is unknown. Each aborted commit also costs a read.
- Adapters outside this crate have to return the version from `write`.
