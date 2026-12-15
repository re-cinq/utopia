import assert from "node:assert/strict";
import test from "node:test";
import { providerEntry, launchPage } from "./support/page-harness.mjs";

const entry = providerEntry({
  imports: "import { DeploymentAdmin } from '/src/pages/Settings.tsx';",
  element: "React.createElement(DeploymentAdmin)",
});

const deployment = {
  open_registration: false, worker_concurrency: 4, default_model_concurrency: 2,
  default_ontology_lang: "en", model_limits: [], models_in_use: [],
};
const installUrl = "https://github.com/apps/utopia/installations/new";
const status = [{
  host: "github.com", install_url: installUrl,
  installations: [
    { installation_id: 1, account_login: "re-cinq", account_type: "Organization", repository_selection: "all", suspended: false },
    { installation_id: 2, account_login: "octocat", account_type: "User", repository_selection: "selected", suspended: true },
  ],
}];

async function openDeployment(t, { isAdmin = true, statusResponse }) {
  const { page, open } = await launchPage(t, entry);
  const statusCalls = [];
  await page.route("**/api/**", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: isAdmin } });
    if (pathname === "/api/v1/admin/deployment") return route.fulfill({ json: deployment });
    if (pathname === "/api/v1/github-app/status") {
      statusCalls.push(pathname);
      return route.fulfill(statusResponse ?? { json: status });
    }
    return route.fulfill({ status: 404, json: { error: `unexpected ${pathname}` } });
  });
  await open("/host/deployment");
  return { page, statusCalls };
}

test("Settings hides the GitHub App section and never asks for its status when the user is not an admin", { timeout: 45_000 }, async (t) => {
  const { page, statusCalls } = await openDeployment(t, { isAdmin: false });
  await page.getByText("Registration").first().waitFor().catch(() => {});
  await page.waitForTimeout(1_000);
  assert.equal(await page.getByText("GitHub App", { exact: true }).count(), 0);
  assert.deepEqual(statusCalls, []);
});

test("GitHub App section shows a load error, not the not-configured sentence, when the status call returns 500", { timeout: 45_000 }, async (t) => {
  const { page } = await openDeployment(t, { statusResponse: { status: 500, json: { error: "boom" } } });
  await page.getByText("GitHub App", { exact: true }).waitFor();
  await page.getByRole("button", { name: "Retry" }).waitFor();
  assert.equal(await page.getByText("GitHub App is not configured on this server").count(), 0);
});

test("GitHub App section links Install on GitHub to the install url and lists re-cinq and octocat", { timeout: 45_000 }, async (t) => {
  const { page } = await openDeployment(t, {});
  const link = page.getByRole("link", { name: "Install on GitHub" });
  await link.waitFor();
  assert.equal(await link.getAttribute("href"), installUrl);
  assert.equal(await link.getAttribute("target"), "_blank");
  await page.getByText("re-cinq").waitFor();
  await page.getByText("all repositories").waitFor();
  await page.getByText("octocat").waitFor();
  await page.getByText("selected repositories").waitFor();
  await page.getByText("suspended").waitFor();
});

const emptyHost = (host) => ({ host, install_url: `https://${host}/apps/utopia/installations/new`, installations: [] });

test("GitHub App section says it is not configured on this server when the status is an empty list", { timeout: 45_000 }, async (t) => {
  const { page } = await openDeployment(t, { statusResponse: { json: [] } });
  await page.getByText("GitHub App is not configured on this server").waitFor();
  assert.equal(await page.getByRole("link", { name: "Install on GitHub" }).count(), 0);
});

test("GitHub App section says no account has installed it yet for a host without installations", { timeout: 45_000 }, async (t) => {
  const { page } = await openDeployment(t, { statusResponse: { json: [emptyHost("github.com")] } });
  await page.getByText("No account has installed it yet").waitFor();
  assert.equal(await page.getByText("GitHub App is not configured on this server").count(), 0);
});

test("GitHub App section lists acme.ghe.com before github.com when the API sorts them that way", { timeout: 45_000 }, async (t) => {
  const { page } = await openDeployment(t, { statusResponse: { json: [emptyHost("acme.ghe.com"), emptyHost("github.com")] } });
  await page.getByText("github.com", { exact: true }).waitFor();
  const hrefs = await page.getByRole("link", { name: "Install on GitHub" }).evaluateAll((links) => links.map((link) => link.getAttribute("href")));
  assert.deepEqual(hrefs, [
    "https://acme.ghe.com/apps/utopia/installations/new",
    "https://github.com/apps/utopia/installations/new",
  ]);
});
