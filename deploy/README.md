# deploy/

The Helm chart re:cinq runs Utopia with, and one values file per cluster.

`chart/` renders Utopia, its CNPG Postgres, the data volume, the ingress, the network policies and the ExternalSecrets that read credentials from the cluster's Secret Manager. `clusters/<name>.values.yaml` is what Argo CD on that cluster deploys, on every merge to `re-dev`, the default branch. The convention is described in re-cinq/infrastructure, `docs/deploying.md`.

To ship a new image, push a `v*` tag (or run the Release workflow by hand with a tag name): the workflow builds the image, then commits its tag and digest into the cluster's values file on `re-dev`, and Argo CD deploys that commit. The `re.N` at the end of a `v0.1.0-re.N` tag is compiled into the server and is the version the UI shows in the top bar. To roll back, change `image.digest` back by hand and merge.

Render locally:

```sh
helm template utopia deploy/chart -n utopia -f deploy/clusters/internal-cluster.values.yaml
```

## Sign-in with Microsoft Entra

Not yet run against a real Entra tenant. What the code needs from it:

- `oidc.issuer` is `https://login.microsoftonline.com/<tenant id>/v2.0`, with the tenant's GUID and not its domain name: the tokens carry the GUID.
- `oidc.allowedDomains` lists the email domains whose people get an account on first sign-in.
- The app registration is single-tenant, and its client id and secret go in the `utopia-oauth` Secret.
- The redirect URI `https://<hostname>/api/v1/auth/oidc/callback` is registered under the platform "Web", not under "Single-page application" or "Mobile and desktop applications", and "Allow public client flows" stays on No. Utopia redeems the sign-in code on its server with the client secret, which is what the Web platform is for. With the URI under "Single-page application", Entra refuses that request: the sign-in ends on the login page with `sso_error=denied`, and the log says `single sign-on rejected code="denied"` with a reason such as `token endpoint: status 401 Unauthorized`. Other refusals of the code look the same, so check the platform in the app registration first.
- Under Token configuration, the ID token carries the optional claims `email` and `xms_edov`. The app manifest sets the same with `"optionalClaims": { "idToken": [ { "name": "email" }, { "name": "xms_edov" } ] }`. Entra sends no `email_verified`; `xms_edov` is its statement that the owner of the email's domain is verified, and Utopia opens an account only when it is true.

A person whose token has no `email`, or no true `xms_edov`, is sent back to the login page and gets no account.

When Entra refuses the sign-in at its token endpoint, the person is sent back to the login page with `sso_error=denied`, and the page says no more than that. The reason is in the server log (`single sign-on rejected`) and in the audit entry `auth.oidc_login_failed`: the status, then Entra's `error` and `error_description` on one line and cut at 300 characters, for example `token endpoint: status 401 Unauthorized: invalid_client: AADSTS7000218: …`. Nothing else from Entra's answer is logged.

## Gemini on Vertex AI without an API key

On GKE the pod can call Vertex AI as a Google service account, so no key is pasted into Utopia ([RC-049](../docs/decisions/re-cinq/RC-049-a-workspace-without-model-settings-runs-on-the-deployments-own.md)). Three things make it work:

- `googleServiceAccount` names the Google service account. The chart annotates the pod's ServiceAccount `utopia` with it and opens egress to the metadata server. The account needs `roles/aiplatform.user`, and the Kubernetes service account `<namespace>/utopia` needs `roles/iam.workloadIdentityUser` on it; for the internal cluster both are in re-cinq/infrastructure, `projects/internal/utopia.tf`.
- `UTOPIA_GOOGLE_IDENTITY_FOR` under `env` names the one base URL that is sent the pod's token, `https://aiplatform.googleapis.com/v1/projects/<project>/locations/<location>`. Only an endpoint at that URL or on a path under it, in a workspace with no key of its own for it, is called this way, so the token reaches no other project or endpoint on the same host.
- `UTOPIA_DEFAULT_CHAT_BASE_URL`, `UTOPIA_DEFAULT_CHAT_MODEL`, `UTOPIA_DEFAULT_EMBED_BASE_URL`, `UTOPIA_DEFAULT_EMBED_MODEL` and `UTOPIA_DEFAULT_EMBED_DIM` under `env` are the models a workspace runs with when it has set none. The chat endpoint is Vertex's OpenAI-compatible one, `https://aiplatform.googleapis.com/v1/projects/<project>/locations/<location>/endpoints/openapi`; the embedding endpoint stops at `…/locations/<location>`, because Utopia calls Vertex's own embedding method. Both models are named `publisher/model`, for example `google/gemini-embedding-001`.
- `UTOPIA_LOCK_MODEL_DEFAULTS: "true"` under `env` makes those defaults the only models: they replace what a workspace saved, and its settings page shows them read-only. Leave it unset where a workspace embeds with a model of its own, since its vectors were made with that model.

A workspace that typed its own endpoint and model keeps them. To move such a workspace to the default, clear its chat and embedding settings on the settings page; the card then says it is using the deployment default. Clear the embedding settings only if the default embedding model and dimensions are the ones its documents were embedded with, or embed its documents again.

The pod's image has no `curl`, so check the identity from a debug container in the pod, which shares its network and identity: `kubectl debug -n <namespace> <pod> -it --image=curlimages/curl -- curl -H 'Metadata-Flavor: Google' http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/email` prints the Google service account.

## GitHub App

GitHub sources can read through a GitHub App instead of a personal token pasted into each source ([RC-074](../docs/decisions/re-cinq/RC-074-a-github-source-reads-through-the-deployments-github-app.md)). An organisation installs the App once; every source on that host whose repository it owns then reads with a short-lived installation token, narrowed to that one repository and read-only. The App's webhook queues a sync as soon as something is pushed, opened or commented on. Without the App, sources read with their pasted token, or unauthenticated, as before.

Utopia reads its Apps from one JSON file at boot, named by `UTOPIA_GITHUB_APPS_FILE`, one entry per host. Nothing about the App is entered in the UI, and no App settings are kept in the database.

```json
[
  {
    "host": "github.com",
    "app_id": 123456,
    "slug": "utopia-acme",
    "private_key": "-----BEGIN RSA PRIVATE KEY-----\n...\n-----END RSA PRIVATE KEY-----\n",
    "webhook_secret": "...",
    "webhook_secret_previous": "..."
  },
  {
    "host": "infoniqa-gmbh.ghe.com",
    "app_id": 42,
    "slug": "utopia-suitefy",
    "private_key": "...",
    "webhook_secret": "..."
  }
]
```

- `host` is `github.com`, a `*.ghe.com` host, or a GitHub Enterprise Server host; the API address is derived from it the same way as for a source.
- `app_id` and `private_key` sign the request for an installation token. The key is the PEM GitHub generates for the App, inline with `\n` line breaks.
- `slug` makes the install link, `https://<host>/apps/<slug>/installations/new`.
- `webhook_secret` checks `X-Hub-Signature-256` on every delivery. `webhook_secret_previous` is optional and is accepted too, for rotation. The file is read only when the server starts, so rotate in this order: put the new secret in `webhook_secret` and the old one in `webhook_secret_previous`, and restart Utopia; then set the new secret on GitHub; then remove `webhook_secret_previous` and restart again.

The server refuses to start, naming the host, when two entries share a host, a key is not an RSA PEM, or a webhook secret is empty.

In the chart, put the file in a Secret under the key `apps.json` and name it in `githubApps.secretName`. The chart mounts it read-only at `/etc/utopia/github-apps/` and sets `UTOPIA_GITHUB_APPS_FILE` to `apps.json` in it. Left empty, the default, nothing is mounted and there is no App.

On GitHub, for each host:

- Permissions, all read-only: Contents, Issues, Pull requests, Metadata.
- Events: Push, Issues, Issue comment, Pull request. Installation events come with every App.
- Setup URL: `https://<hostname>/api/v1/github-app/<host>/callback`.
- Webhook URL: `https://<hostname>/api/v1/webhooks/github/<host>`, with the `webhook_secret` above.
- "Any account" lets other organisations install it; "Only on this account" keeps it to the owner.

Then a system admin opens Administration → Deployment → GitHub App and follows "Install on GitHub". GitHub sends them back to the callback, Utopia checks the installation with GitHub and lists the account. The list is also refreshed from GitHub at every boot and kept current by `installation` webhooks. A source finds its installation by its repository's owner on the same host. A sync reads with one installation token, handed out with at least 45 minutes left, so a single sync running longer than about 45 minutes may fail; an issue source whose import window keeps taking longer than that can keep failing until it is read with a personal token (a stored token wins over the App). A token stored on a source wins over the App; to move an existing source over, tick "Stop using a stored token and read through the GitHub App" in its settings.

## Backups and restore

`database.backup.objectStore` (a barman ObjectStore `configuration`, here GCS) sends a nightly base backup and continuous WAL through the barman-cloud plugin. The cluster's Kubernetes service account `utopia-db` reaches the bucket through Workload Identity; the Google service account and the bucket are defined in re-cinq/infrastructure, `projects/internal/database-backups.tf`.

`database.restore.host` names another CNPG primary to be born from, with `pg_basebackup` over TLS as its `streaming_replica` user. While `database.restore.replica` is true the cluster streams from that primary and serves reads only. Setting it to false promotes the cluster; Utopia then runs its migrations and serves writes. Leave `host` set afterwards: CNPG reads `bootstrap` only when the cluster is created.

## Cutover from n8n-cluster

The old `utopia-db` primary on n8n-cluster is exposed on an internal address only the new cluster's nodes may reach; the new cluster is born from it and follows it as a streaming replica. The freeze is the few minutes it takes to stop the old app, let the replica catch up, promote and move the data volume:

1. Scale the old deployment to zero.
2. Wait until `pg_last_wal_replay_lsn()` on the new cluster equals `pg_current_wal_lsn()` on the old one, then merge `database.restore.replica: false`.
3. Copy the data volume (`/app/data`, files and index) from the old volume to the new one, through the bucket with `gcloud storage rsync`.
4. Delete the old ingress; the old external-dns drops the record and the new one creates it within two minutes.
