# Utopia Helm chart

This chart is community-maintained. The supported way to run Utopia is still
`docker-compose.yml` at the root of the repo, and this chart follows it: the
image tag defaults to the chart's `appVersion`, which CI keeps equal to the
compose default.

It runs one replica with a `Recreate` rollout on a single `ReadWriteOnce`
volume, because the data directory (original files, full-text index) and the
worker belong to one process. Everything optional is off by default.

## With your own Postgres

You need Postgres 16 or newer with pgvector. Before the first start, create
the owner, the database, the extension and the `utopia_app` runtime role as a
superuser. This is what `docker/init-app-role.sh` does for compose:

```sql
CREATE ROLE utopia LOGIN PASSWORD '<owner password>';
CREATE DATABASE utopia OWNER utopia;
\c utopia
CREATE EXTENSION IF NOT EXISTS vector;
CREATE ROLE utopia_app LOGIN PASSWORD '<app password>';
GRANT CONNECT ON DATABASE utopia TO utopia_app;
```

The migrations run as the owner and grant `utopia_app` the tables it needs,
so the role must exist before the first start. The app then runs as
`utopia_app`, which can append to the audit log but not change it.

```bash
kubectl create secret generic utopia-db \
  --from-literal=database-url='postgres://utopia_app:<app password>@<host>:5432/utopia' \
  --from-literal=migration-url='postgres://utopia:<owner password>@<host>:5432/utopia'
helm install utopia deploy/chart --set database.existingSecret=utopia-db
```

To skip the runtime role, leave out `migration-url` and point `database-url`
at the owner. `database.url` and `database.migrationUrl` also work instead of
a Secret you create, and the chart then writes the Secret itself.

## With CloudNativePG

With the [CloudNativePG](https://cloudnative-pg.io) operator installed, the
chart can create a one-instance cluster with pgvector and `utopia_app`, and
generate its password:

```bash
helm install utopia deploy/chart --set database.mode=cloudnativepg
```

## Keys

Without other settings the app keeps its credential key in `secret.key` on the
data volume and its JWT secret in the database, so back up the volume together
with the database. To hold them in Kubernetes instead, set `keys.existingSecret` to
a Secret with the keys `secret-key` and `jwt-secret`.

## Reaching it

`kubectl port-forward svc/utopia 1516:80` opens it on http://localhost:1516.
For an Ingress, set `ingress.enabled=true` and `ingress.host`, plus
`ingress.tlsSecretName` for TLS. Uploads go up to 100 MB, so the controller
must allow request bodies that large. Other app settings, such as single
sign-on, go in `extraEnv`, with the names from `.env.example`.
