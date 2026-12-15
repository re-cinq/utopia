import type { GithubAppHostStatus } from "../api";

export interface GithubAppAccountRow {
  key: number;
  login: string;
  allRepositories: boolean;
  suspended: boolean;
}

export interface GithubAppHostRow {
  host: string;
  installUrl: string;
  accounts: GithubAppAccountRow[];
}

export type GithubAppRows =
  | { kind: "not-configured" }
  | { kind: "hosts"; hosts: GithubAppHostRow[] };

export function githubAppRows(status: GithubAppHostStatus[]): GithubAppRows {
  if (status.length === 0) return { kind: "not-configured" };
  return {
    kind: "hosts",
    hosts: status.map((host) => ({
      host: host.host,
      installUrl: host.install_url,
      accounts: host.installations.map((installation) => ({
        key: installation.installation_id,
        login: installation.account_login,
        allRepositories: installation.repository_selection === "all",
        suspended: installation.suspended,
      })),
    })),
  };
}
