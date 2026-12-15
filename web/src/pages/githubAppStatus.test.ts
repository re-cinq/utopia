import { describe, expect, it } from "vitest";
import type { GithubAppHostStatus, GithubAppInstallation } from "../api";
import { githubAppRows } from "./githubAppStatus";

const installation = (over: Partial<GithubAppInstallation>): GithubAppInstallation => ({
  installation_id: 1,
  account_login: "re-cinq",
  account_type: "Organization",
  repository_selection: "all",
  suspended: false,
  ...over,
});
const host = (over: Partial<GithubAppHostStatus>): GithubAppHostStatus => ({
  host: "github.com",
  install_url: "https://github.com/apps/utopia/installations/new",
  installations: [],
  ...over,
});

describe("githubAppRows", () => {
  it("is not-configured when no host has an App", () => {
    expect(githubAppRows([])).toEqual({ kind: "not-configured" });
  });

  it("lists a host with no accounts when nobody has installed it", () => {
    expect(githubAppRows([host({})])).toEqual({
      kind: "hosts",
      hosts: [{ host: "github.com", installUrl: "https://github.com/apps/utopia/installations/new", accounts: [] }],
    });
  });

  it("marks a suspended installation as suspended", () => {
    const rows = githubAppRows([host({ installations: [installation({ suspended: true })] })]);
    expect(rows).toMatchObject({
      hosts: [{ accounts: [{ login: "re-cinq", suspended: true }] }],
    });
  });

  it("tells an all-repositories installation from a selected-repositories one", () => {
    const rows = githubAppRows([
      host({
        installations: [
          installation({ installation_id: 1, account_login: "re-cinq", repository_selection: "all" }),
          installation({ installation_id: 2, account_login: "octocat", repository_selection: "selected" }),
        ],
      }),
    ]);
    expect(rows).toMatchObject({
      hosts: [{ accounts: [
        { key: 1, login: "re-cinq", allRepositories: true, suspended: false },
        { key: 2, login: "octocat", allRepositories: false, suspended: false },
      ] }],
    });
  });
});
