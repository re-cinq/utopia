# re-cinq/utopia

This is re:cinq's fork of [deeplethe/utopia](https://github.com/deeplethe/utopia). We run it as
Lore's content store, build features here at our own pace, and send each one upstream once it is
finished and proven. Upstream stays the source of truth: anything that can live there should end
up there.

## Branches

| Branch | What it is | Who writes it |
| --- | --- | --- |
| `main` | A mirror of upstream `main` (its release branch) | Sync only, never commit |
| `dev` | A mirror of upstream `dev` | Sync only, never commit |
| `re-dev` (default) | Upstream `dev` plus our features. Every release is cut from here | PRs into this repo |

Upstream changes reach `re-dev` by merging `dev` into it after syncing `dev` from upstream:

```sh
git fetch upstream
git push origin upstream/dev:dev upstream/main:main
git switch re-dev && git merge origin/dev
```

## English comments

This fork's comments are in English. Upstream writes them in Chinese, so every sync from upstream
brings some new Chinese. After merging `dev` into `re-dev`, translate only the new lines:

```sh
python3 scripts/cjk/find.py --since <re-dev before the merge>   # new Chinese comment lines
# translate them, one line in and one line out (rules in scripts/cjk/README.md)
git diff --name-only | xargs python3 scripts/cjk/guard.py       # must print nothing
```

Open the result as its own PR into `re-dev`. If a merge conflicts on a line we translated, take
upstream's text and translate it again. A few comments keep Chinese on purpose, where the characters
are the point: test data names, Chinese date formats, look-alike characters.

Only comments are translated. Strings, test data, `web/src/i18n/zh.ts`, the `*.zh-CN.md` files and
`scripts/bench` stay as upstream has them. Nothing translated is ever sent upstream: upstream PRs
branch from upstream `dev`.

## Building a feature

1. Branch from `re-dev` and open a PR against `re-dev` in this repo.
2. CI runs the same checks as upstream (fmt, clippy `-D warnings`, `cargo test --workspace`, the
   migrations twice) on the PR and on every push to `re-dev`.
3. Merge when it is green and reviewed.

## Tests with a large base

The test database has no useful statistics on `facts`, so Postgres guesses its plans there. A test that
puts a very large number of statements in a base (`BIND_AT_ONCE_LIMIT`, 100,000) can meet a guessed plan
that reads the whole base for every deleted statement, which stalled CI for up to an hour (#221). Such a
test:

- holds `utopia_store::test_db::LARGE_BASE` for its whole run, so these tests run one after the
  other, and
- cleans up with `utopia_store::test_db::delete_large_organization(org)`, which runs `ANALYZE facts`
  first, instead of its own `DELETE FROM organizations`, and
- calls `utopia_store::test_db::analyze_large_base(pool)` right after it writes the large number of
  rows, before it reads or writes them again. A plan Postgres made earlier on the same pooled
  connection, for a nearly empty table, is otherwise used again: a trigger on `fact_evidence` then
  scanned all of `facts` once per new row, and the test hung whenever the pool handed it the same
  connection twice.

The `test` job stops after 40 minutes (it takes about 10). When it does, the log names each test
that ran for over 60 seconds: start there.

## Releases

Tag `re-dev` as `v0.1.0-re.N` (annotated, the next free N: check `git ls-remote --tags origin`).
The `release.yml` workflow builds and publishes `ghcr.io/re-cinq/utopia:0.1.0-re.N`. Lore pins the
tag and digest in `infra/terraform/variables.tf` (`utopia_image_tag` / `utopia_image_digest`), so a
deploy is a Lore PR followed by `terraform apply`.

Push one tag at a time: GitHub starts no workflow for a push that carries more than three tags.

A migration that indexes a large table (`fact_evidence`, `facts`, …) leaves the build to an admin
on a large base: Utopia runs its migrations before it opens its port, as a role that cannot raise
`temp_file_limit`, and the internal cluster replaces its one pod, so the build would keep Utopia down
or fail. The migration warns and changes nothing, not even an index that is not valid yet, which may be the
admin's build still running (9025 does so above 5 million rows or 1 GB on disk). Before or right
after the release, an admin, in a superuser session on the database pod:

1. checks free disk: the build needs room for the sort and the index, about twice the table's
   primary key (`pg_relation_size('fact_evidence_pkey')`), and writes about as much WAL;
2. runs `SET maintenance_work_mem = '1GB'; SET temp_file_limit = -1;` and then the migration's
   `CREATE INDEX CONCURRENTLY IF NOT EXISTS …` with the same definition;
3. checks `SELECT indisvalid FROM pg_index WHERE indexrelid = '<index>'::regclass` is true; a failed
   build leaves an invalid index: drop it and build again.

## Migrations

Utopia's migrator refuses to start when a migration it has applied is missing from the code
(`ignore_missing` is off), and upstream numbers its migrations in sequence. So:

- **A migration that exists only here is numbered from `9000` up** (`9000_…sql`, `9001_…sql`), and
  keeps that number forever: once it has run in production it can never be renamed or removed.
- **It is idempotent**: `CREATE … IF NOT EXISTS`, `ADD COLUMN IF NOT EXISTS`, `CREATE INDEX IF NOT
  EXISTS`, and backfills guarded so that a second run changes nothing.
- **When the feature goes upstream**, its migration there takes upstream's next number and is
  written the same idempotent way. After the sync, `re-dev` carries both files: on an existing
  database the upstream copy runs second and does nothing, and on a fresh one our `9000` copy runs
  second and does nothing.
- `CURRENT_SCHEMA_VERSION` in `crates/utopia-cli/src/main.rs` counts migration files, so a
  fork-only migration bumps it here, and a sync that brings upstream migrations is reconciled by
  recounting.

## Decision records

A decision record for a fork-only feature goes in `docs/decisions/re-cinq/`, numbered `RC-001`,
`RC-002`… It takes upstream's next number only when its feature is agreed upstream, so the two
numberings never collide.

## Sending a feature upstream

Upstream's maintainer reviews carefully and quickly. These rules keep that sustainable:

1. Agree the shape in an upstream issue first, and wait for a yes. "Not now" means not now.
2. At most one open upstream PR per feature, and only a few in total.
3. Each PR is under 500 changed lines, branched from upstream `dev` (this repo's `dev`), one
   commit with a one-sentence message, signed off (`git commit -s`), and every test fails without
   its change.
4. Answer review within a day, every point.
5. Don't edit the same shared text (ADR 0014's decisions, the `auth.rs` route list,
   `web/src/docs/*.md`) in two open PRs.
6. Change an upstream decision record with a dated note, never in place.

Upstream PRs are opened from this repo (`re-cinq:<branch>` → `deeplethe:dev`).
