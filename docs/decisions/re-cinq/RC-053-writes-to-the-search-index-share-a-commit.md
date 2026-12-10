# RC-053 · Writes to the search index share a commit

> re:cinq fork only. Status: proposed. Upstream: not yet proposed.

## Context

The full-text index has one writer. Every write to it, a document's chunks after processing or a deletion, took the
writer's lock, staged its change and committed on its own.

Measured on the internal cluster on 10 Dec 2026, with 45,000 `process_document` jobs queued and 24 worker slots:

- The index committed about 7 times a second, 103 ms apart at the median.
- 467 documents a minute finished, each job taking 2.4 s. About 19 of the 24 slots held a document job at any time:
  19 jobs waiting 0.13 s each for the writer is 2.4 s.
- At most 10 of 44 database connections were busy, the application used 1.2 of its 2 CPUs, and memory stood at 26 %
  of its limit.

So the commit was the limit, and more worker slots would only have added callers waiting for the writer.

## Decision

**A caller hands in its write and returns when a commit has carried it and the reader sees it.**
([validated by a_write_is_readable_when_its_call_returns](crates/utopia-search/src/commit_tests.rs#L42))
**Writes that arrive while a commit runs wait together, and the next commit carries them all.** One of the waiting
callers makes that commit for the others; there is no background thread and no timer, so a single write commits at
once, as before. ([validated by writes_that_arrive_during_a_commit_share_the_next_one](crates/utopia-search/src/commit_tests.rs#L65))
**The writes of one commit apply in the order they were asked for,** so a document rebuilt twice, or deleted and
written again, ends as its last write says.
([validated by writes_in_one_commit_apply_in_the_order_they_were_asked_for](crates/utopia-search/src/commit_tests.rs#L105))

**Clearing the index commits alone.** Tantivy's clear drops the committed segments but not documents staged before it
in the same commit, so a document written just before a clear would come back with it.
([validated by a_clear_commits_alone_so_a_document_written_before_it_does_not_come_back](crates/utopia-search/src/commit_tests.rs#L141))

A commit carries at most 256 writes. The document pipeline hands its chunks over (`reindex_document_owned`), so a
waiting write holds its text once. When a commit fails, nothing of it is kept and every caller in it gets the error,
so each job retries its own document. A caller that panics while committing still reports to the others.

## Consequences

On a developer machine, 24 callers indexing 1,008 one-chunk documents took 35.2 s with a commit per write (29 a
second, 1,008 commits) and 5.8 s with shared commits (173 a second, 84 commits).

The number of callers that can wait is the number of worker slots plus the API's requests, as before: nothing queues
without a caller blocked on it. The worker's gates on memory and database connections are unchanged, and they now
meet a higher rate of finished documents: what limits `process_document` after this is not known yet.

One failed write fails the other writes of its commit. A document job retries its own. A deletion asked for through
the API is not retried by anyone, as it was not when its own commit failed; what can fail here is the writer or the
disk, which fails every write, not one document's content.
