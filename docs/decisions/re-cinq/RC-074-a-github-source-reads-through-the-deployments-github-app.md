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
host and an empty webhook secret. Without the variable there is no App and nothing changes.

**2. A system admin installs the App, and Utopia asks GitHub before keeping it.** GitHub's setup URL brings the admin
back to `GET /api/v1/github-app/{host}/callback?installation_id=…`. Utopia refuses a caller without a session or who
is not a system admin, a host without an App, and an id that is not all digits, all before calling GitHub. It then asks
`GET /app/installations/{id}` as the App; a 404 means the installation is not this App's and nothing is kept. Kept
installations live in `github_installations`, one per account and host; a reinstall, which GitHub gives a new id,
replaces the old row. `GET /api/v1/github-app/status` (admins) lists each host with its install link and accounts.

**3. A source without its own token reads through its owner's installation on its host.** Order: a pasted
`auth_header` wins; otherwise, when the source's host has an App and its repository's owner has an installation there,
Utopia mints an installation token for that one repository with read access to contents, issues, pull requests and
metadata, and keeps it until five minutes before it expires; otherwise it reads unauthenticated, as before. An
installation on another host is never used. A suspended installation stops the read with
"GitHub App installation for <owner> is suspended" before any request.

**4. At boot each App's installations are reconciled with GitHub,** in the background so boot never waits on GitHub.
Rows GitHub no longer lists are removed only after the whole list was read; an outage or a failed page removes
nothing, and one App's failure does not stop another's.

**5. The App's webhook is `POST /api/v1/webhooks/github/{host}`.** It answers 404 for a host without an App, 401 unless
`X-Hub-Signature-256` is an HMAC-SHA256 of the raw body under the current or previous secret, and 400 without a
delivery id. Each delivery is taken once (`github_webhook_deliveries`); a delivery that fails to apply is released and
answered 500, so GitHub's redelivery is not swallowed. `installation` events keep the installations current. A push to
the default branch wakes `github_repo` sources of that repository and host; `issues` and `issue_comment` wake
`github_issues` sources; `pull_request` wakes those that read pull requests. Waking queues the source's normal sync.

## Consequences

- Sources stop needing personal tokens, and their reach is the installation's, narrowed per read to one repository.
- A push or a new comment reaches the base within a sync, not at the next scheduled read.
- Which repositories an installation sees is decided on GitHub, not in Utopia; there is no repository picker.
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

4. To rotate the webhook secret, set the new one on GitHub, move the old one to `webhook_secret_previous`, and remove
   it once GitHub signs with the new one.
5. In Utopia, Administration → Deployment → GitHub App → "Install on GitHub". GitHub sends the admin back and the account
   appears in the list. ([validated by an_admin_callback_records_the_installation](crates/utopia-server/src/api/github_app_routes_tests.rs#L246),
   [GitHub App section links Install on GitHub to the install url and lists re-cinq and octocat](web/tests/settings-github-app.test.mjs#L55))
   A GitHub source whose token field is left empty then reads through it.
   ([validated by a_source_without_a_pat_reads_through_the_installation](crates/utopia-server/src/github_app_sync_tests.rs#L264))
   An existing source keeps its stored token until "Stop using a stored token and read through the GitHub App" is
   ticked in its settings. ([validated by an_explicit_auth_header_wins_over_the_app](crates/utopia-server/src/github_app_sync_tests.rs#L237),
   [saving an edited source without ticking the box sends no auth_header](web/tests/library-github-token-hint.test.mjs#L86),
   [ticking the box sends auth_header null](web/tests/library-github-token-hint.test.mjs#L94))
