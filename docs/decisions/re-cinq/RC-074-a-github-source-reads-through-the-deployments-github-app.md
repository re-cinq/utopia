# RC-074 · A GitHub source reads through the deployment's GitHub App, and wakes up when GitHub says something changed

> re:cinq fork only. Status: proposed 2026-12-15. Builds on [0013](../0013-a-source-should-hand-over-its-history.md)
> (sources and their checkpoints) and on the GitHub Enterprise host of #1605.
> Upstream: proposed in deeplethe/utopia#1607; the upstream copy will take the next free number there.

## Context

A GitHub source (`github_issues`, `github_repo`) reads with a token someone pasted into it, sealed in
`config.auth_header`. A team with many repositories ends up with many long-lived personal tokens, each tied to
whoever pasted it and each with that person's full reach. A source also learns about new commits, issues and pull
requests only on its next scheduled read.

Lore solves the same problem with one GitHub App per deployment: an organisation installs it once, the server mints
short-lived tokens from the installation, and GitHub's webhook says when something changed.

## Decision

**1. A deployment may name one GitHub App per host.** `UTOPIA_GITHUB_APPS_FILE` points at a JSON array of
`{host, app_id, slug, private_key, webhook_secret, webhook_secret_previous?}`. Hosts follow the GitHub source's host
rule (#1605): empty and `github.com` are the same host, a `*.ghe.com` tenant and a GitHub Enterprise Server host are
others. Boot refuses a file it cannot read or parse, two Apps for one host, a key that is not an RSA PEM, a plain-http
host and an empty webhook secret. A file that is not a list of Apps stops boot naming only the line and column, never
its contents, which hold the keys and secrets. ([validated by a_malformed_apps_file_never_repeats_its_contents_in_the_error](crates/utopia-server/src/github_app_tests.rs#L91))
Without the variable there is no App and nothing changes.

**2. A system admin installs the App, and Utopia asks GitHub before keeping it.** GitHub's setup URL brings the admin
back to `GET /api/v1/github-app/{host}/callback?installation_id=…`. Utopia refuses a caller without a session or who
is not a system admin, a host without an App, and an id that is not all digits, all before calling GitHub. It then asks
`GET /app/installations/{id}` as the App; a 404 means the installation is not this App's and nothing is kept. Kept
installations live in `github_installations`, one per account and host; a reinstall, which GitHub gives a new id,
replaces the old row. `GET /api/v1/github-app/status` (admins) lists each host with its install link and accounts.

**3. A source without its own token reads through its owner's installation on its host.** Order: a pasted
`auth_header` wins; otherwise, when the source's host has an App and its repository's owner has an installation there,
Utopia mints an installation token for that one repository with read access to contents, issues, pull requests and
metadata, and keeps it until 45 minutes before it expires; otherwise it reads unauthenticated, as before. An
installation on another host is never used. A suspended installation stops the read with
"GitHub App installation for <owner> is suspended" before any request.

**4. At boot each App's installations are reconciled with GitHub,** in the background so boot never waits on GitHub.
Rows GitHub no longer lists are removed only after the whole list was read; an outage or a failed page removes
nothing, and one App's failure does not stop another's. The listing follows every `Link` header's `rel=next`, in any
valid spelling, and refuses a next page on another origin than the App's API, with an error rather than a short list,
so the App's token goes nowhere else. App API calls follow no redirects: a 3xx answer is an error, so the App's
token is never sent to the address a redirect names. ([validated by a_redirect_from_the_app_api_is_not_followed_and_never_reaches_the_other_server](crates/utopia-server/src/github_app_tests.rs#L599),
[validated by a_next_page_named_in_a_second_link_header_is_followed](crates/utopia-server/src/github_app_tests.rs#L561),
[validated by an_unquoted_next_relation_is_followed](crates/utopia-server/src/github_app_tests.rs#L583),
[validated by a_next_relation_with_spaces_around_the_equals_sign_is_followed](crates/utopia-server/src/github_app_tests.rs#L628),
[validated by a_next_page_on_another_origin_is_refused_and_never_sent_the_app_token](crates/utopia-server/src/github_app_tests.rs#L536))
The database clock is read before GitHub is asked, and a row written after that moment, by a webhook during the
listing, is left as it is: neither overwritten nor removed.
([validated by a_suspension_recorded_while_github_was_listing_is_not_undone](crates/utopia-server/src/github_app_reconcile_tests.rs#L416),
[validated by an_installation_recorded_while_github_was_listing_is_kept](crates/utopia-server/src/github_app_reconcile_tests.rs#L442))

**5. The App's webhook is `POST /api/v1/webhooks/github/{host}`.** It answers 404 for a host without an App, 401 unless
`X-Hub-Signature-256` is an HMAC-SHA256 of the raw body under the current or previous secret, and 400 without a
delivery id. A delivery is remembered
(`github_webhook_deliveries`) only after it applied, so a failed one answers 500 and its redelivery is applied; a
redelivery already applied is answered 200 and ignored. GitHub does not retry a failed delivery by itself: one
answered 500 is redelivered by hand from the App's "Advanced" settings on GitHub. ([validated by a_delivery_is_not_remembered_while_it_is_still_being_applied](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L853),
[validated by a_redelivery_while_the_first_attempt_is_still_applying_is_applied_too](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L877))
Deliveries are forgotten after 7 days, checked daily. ([validated by deliveries_older_than_seven_days_are_forgotten_and_newer_ones_kept](crates/utopia-store/src/github_installations_tests.rs#L139))
An `installation`, `installation_target` or `installation_repositories` event other than `deleted` is not trusted for its content, which may be late: Utopia asks GitHub for
the installation's current state and records that; a 404 removes the row, any other failure answers 500 and records
nothing. Like reconcile, it reads the database clock before asking GitHub and leaves rows written after that moment. When a newer write spared its own, it asks GitHub again (three attempts) and answers 500 if it still cannot record. The install callback records the same way: a guarded write that asks again. ([validated by a_suspension_recorded_while_the_callback_asks_github_is_not_undone](crates/utopia-server/src/api/github_app_routes_tests.rs#L294),
[validated by a_delayed_unsuspend_event_keeps_the_suspension_github_reports_now](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L803),
[validated by a_delayed_created_event_for_an_installation_github_no_longer_has_keeps_the_current_one](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L782),
[validated by a_github_outage_while_checking_an_installation_event_answers_500_and_records_nothing](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L817),
[validated by an_older_github_answer_arriving_after_a_newer_one_does_not_undo_it](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L907),
[validated by an_installation_target_event_refreshes_the_installation_from_github](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L1039),
[validated by an_installation_repositories_event_refreshes_the_repository_selection](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L1058),
[validated by a_newer_github_answer_skipped_by_an_older_write_is_asked_again_and_recorded](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L955))
`deleted` removes the row. ([validated by installation_deleted_removes_the_row](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L444)) A push to
the default branch wakes `github_repo` sources of that repository and host; `issues` and `issue_comment` wake
`github_issues` sources; `pull_request` wakes those that read pull requests. Waking queues the source's normal sync;
when the source is mid-sync it queues one follow-up sync, so a push that lands after the sync read the repository is not
lost. ([validated by a_push_while_the_source_is_syncing_queues_one_follow_up_sync](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L1003),
[validated by a_second_push_while_a_follow_up_is_queued_adds_no_job](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L1024))
The route accepts bodies up to 25 MiB, GitHub's cap on a payload. ([validated by a_push_larger_than_two_mebibytes_is_accepted](crates/utopia-server/src/api/github_webhook_routes_tests.rs#L1077))

## Consequences

- Sources stop needing personal tokens, and their reach is the installation's, narrowed per read to one repository.
- A push or a new comment reaches the base within a sync, not at the next scheduled read.
- Which repositories an installation sees is decided on GitHub, not in Utopia; there is no repository picker.
- Known limit: deduplication is best effort. Two copies of a delivery racing can both apply and queue one extra
  sync, which is harmless.
- Known limit: an installation deleted while reconcile or an installation event is reading GitHub can come back until
  the next boot's reconcile; meanwhile only that owner's syncs fail.
- Known limit: a sync reads with one installation token, handed out with at least 45 minutes left of its hour, so a
  single sync running longer than about 45 minutes may fail; an issue source whose import window keeps taking longer
  than that can keep failing until it is read with a personal token (a stored token wins over the App). ([validated by a_cached_token_with_less_than_forty_five_minutes_left_is_not_handed_out](crates/utopia-server/src/github_app_tests.rs#L372))
- One source syncs one run at a time: a second sync of a source that is already syncing reads nothing and waits 30 s
  before trying again. ([validated by a_sync_of_a_source_that_is_already_syncing_reads_nothing_and_is_queued_again](crates/utopia-server/src/github_app_sync_tests.rs#L343))
- Sign-in through GitHub and writing to GitHub are out of scope.

## Setting it up

1. On GitHub (or the Enterprise host), create a GitHub App with these read-only permissions: Contents, Issues,
   Pull requests, Metadata. Subscribe to Push, Issues, Issue comment and Pull request events (installation events
   come with any App). Choose "Any account" to let other organisations install it, or "Only on this account".
2. Setup URL: `https://<utopia>/api/v1/github-app/<host>/callback`. Webhook URL:
   `https://<utopia>/api/v1/webhooks/github/<host>`, with a random webhook secret. `<host>` is `github.com` or the
   Enterprise host.
3. Generate a private key and put the file below in a Secret under the key `apps.json`; set the chart's
   `githubApps.secretName` to that Secret. It is mounted read-only and named in `UTOPIA_GITHUB_APPS_FILE`.

   ```json
   [{ "host": "github.com", "app_id": 123456, "slug": "utopia-acme",
      "private_key": "-----BEGIN RSA PRIVATE KEY-----\n…", "webhook_secret": "…" }]
   ```

4. The file is read only at boot. To rotate the webhook secret, put the new one in `webhook_secret` and the old one in
   `webhook_secret_previous` and restart; then set the new one on GitHub; then remove `webhook_secret_previous` and
   restart again.
5. In Utopia, Administration → Deployment → GitHub App → "Install on GitHub". GitHub sends the admin back and the account
   appears in the list. ([validated by an_admin_callback_records_the_installation](crates/utopia-server/src/api/github_app_routes_tests.rs#L246),
   [GitHub App section links Install on GitHub to the install url and lists re-cinq and octocat](web/tests/settings-github-app.test.mjs#L55))
   A GitHub source whose token field is left empty then reads through it.
   ([validated by a_source_without_a_pat_reads_through_the_installation](crates/utopia-server/src/github_app_sync_tests.rs#L263))
   An existing source keeps its stored token until "Stop using a stored token and read through the GitHub App" is
   ticked in its settings. ([validated by an_explicit_auth_header_wins_over_the_app](crates/utopia-server/src/github_app_sync_tests.rs#L236),
   [saving an edited source without ticking the box sends no auth_header](web/tests/library-github-token-hint.test.mjs#L86),
   [ticking the box sends auth_header null](web/tests/library-github-token-hint.test.mjs#L94))
