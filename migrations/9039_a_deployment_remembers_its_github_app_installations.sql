-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent).
--
-- A deployment remembers the GitHub App installations it has seen, per host, so an owner resolves to the installation that can read it.
CREATE TABLE IF NOT EXISTS github_installations (
    host                 TEXT        NOT NULL,
    installation_id      BIGINT      NOT NULL,
    account_login        TEXT        NOT NULL,
    account_type         TEXT        NOT NULL,
    repository_selection TEXT        NOT NULL,
    suspended_at         TIMESTAMPTZ NULL,
    installed_by         UUID        NULL REFERENCES users(id) ON DELETE SET NULL,
    installed_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (host, installation_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS github_installations_host_owner
    ON github_installations (host, lower(account_login));

-- GitHub redelivers; a delivery id is applied once.
CREATE TABLE IF NOT EXISTS github_webhook_deliveries (
    delivery_id TEXT        PRIMARY KEY,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
