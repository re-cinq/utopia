import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage, providerEntry } from "./support/page-harness.mjs";

const hang = () => new Promise(() => {});
const kbRecord = (id) => ({ id, name: id, workspace_id: "ws", my_role: "owner", visibility: "open", description: "", is_default: false });

/** Answers the shell reads every page makes; `handle(route, pathname)` answers the rest and may return a fulfil option, or hang */
async function openPage(t, entry, url, handle) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbRecord("one"), kbRecord("two")] });
    if (pathname === "/api/v1/users" || pathname === "/api/v1/users/deactivated") return route.fulfill({ json: [] });
    if (pathname === "/api/v1/kbs/one/readiness" || pathname === "/api/v1/kbs/two/readiness") return route.fulfill({ json: {} });
    const reply = await handle(route, pathname);
    return route.fulfill(reply ?? { json: {} }).catch(() => {});
  });
  await open(url);
  return page;
}

const loadingState = (page) => page.locator(".u-skel, [role=status]").first();

const rulesEntry = providerEntry({
  imports: "import { RulesPanel } from '/src/pages/RulesPanel.tsx';",
  setup: `const Host = () => React.createElement(RulesPanel, { kbId: 'one', classes: [], attributes: [], relations: [], onError: () => {} });`,
  element: "React.createElement(Host)",
});

test("Rules shows a loading state and no No rules yet text while the rules GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, rulesEntry, "/host/rules", (route, pathname) =>
    pathname === "/api/v1/kbs/one/rules" ? hang() : undefined);
  await loadingState(page).waitFor();
  assert.equal(await page.getByText("No rules yet.").count(), 0);
});

test("Rules shows a Retry button and no No rules yet text when the rules GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, rulesEntry, "/host/rules", (route, pathname) =>
    pathname === "/api/v1/kbs/one/rules" ? { status: 500, json: { error: "Rules are unavailable" } } : undefined);
  await page.getByRole("button", { name: "Retry" }).waitFor();
  assert.equal(await page.getByText("No rules yet.").count(), 0);
});

test("Library shows a loading state and no drop hint while the documents GET hangs", { timeout: 45_000 }, async (t) => {
  const entry = kbRouteEntry({ component: "Library", module: "/src/pages/Library.tsx", path: "library", searchKeys: ["src"] });
  const page = await openPage(t, entry, "/kb/one/library", (route, pathname) => {
    if (pathname === "/api/v1/kbs/one") return { json: kbRecord("one") };
    if (pathname === "/api/v1/kbs/one/documents") return hang();
  });
  await loadingState(page).waitFor();
  assert.equal(await page.getByText(/Drag files here/).count(), 0);
});

test("Members shows no No matches text while the members GET hangs", { timeout: 45_000 }, async (t) => {
  const entry = providerEntry({
    imports: "import { Members } from '/src/pages/Members.tsx';",
    element: "React.createElement(Members, { workspaceId: 'ws' })",
  });
  const page = await openPage(t, entry, "/host/members", (route, pathname) =>
    pathname === "/api/v1/workspaces/ws/members" ? hang() : undefined);
  await loadingState(page).waitFor();
  assert.equal(await page.getByText("No matches").count(), 0);
});

test("KB area shows a loading state, not a blank page, while the KB GET hangs", { timeout: 45_000 }, async (t) => {
  const entry = providerEntry({
    imports: "import { createRouter, createRootRoute, createRoute, RouterProvider, Outlet } from '@tanstack/react-router';\nimport { KbScope } from '/src/pages/KbScope.tsx';",
    setup: `const parent = createRootRoute({ component: Outlet });
const app = createRoute({ getParentRoute: () => parent, id: 'app', component: Outlet });
const kb = createRoute({ getParentRoute: () => app, path: '/kb/$kbId', component: KbScope });
const child = createRoute({ getParentRoute: () => kb, path: 'graph', component: () => React.createElement('p', null, 'Graph page') });
const router = createRouter({ routeTree: parent.addChildren([app.addChildren([kb.addChildren([child])])]) });`,
    element: "React.createElement(RouterProvider, { router })",
  });
  const page = await openPage(t, entry, "/kb/one/graph", (route, pathname) =>
    pathname === "/api/v1/kbs/one" ? hang() : undefined);
  await page.waitForTimeout(1_000);
  assert.equal(await loadingState(page).count(), 1);
});

test("Review shows no Alice row of base one while the review GET of base two hangs", { timeout: 45_000 }, async (t) => {
  const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });
  const counts = {
    pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 1,
    unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
    merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
  };
  const conflict = {
    id: "c-1", reason: "simultaneous", created_at: "2026-12-01T00:00:00Z", predicate_label: "works at",
    old_fact_id: "c-1-old", old_subject: "Alice", old_object: "Acme", old_valid_from: null, old_valid_from_precision: null,
    new_fact_id: "c-1-new", new_subject: "Alice", new_object: "Globex", new_valid_from: "2026-01-01T00:00:00Z",
    new_valid_from_precision: "day", new_confidence: 0.8,
  };
  const page = await openPage(t, entry, "/kb/one/review?queue=conflicts", (route, pathname) => {
    if (pathname === "/api/v1/kbs/one") return { json: kbRecord("one") };
    if (pathname === "/api/v1/kbs/two") return { json: kbRecord("two") };
    if (pathname === "/api/v1/kbs/one/review") return { json: { counts, queue: "conflicts", items: [conflict] } };
    if (pathname === "/api/v1/kbs/two/review") return hang();
  });
  await page.getByRole("button", { name: "Keep both", exact: true }).waitFor();
  await page.evaluate(() => {
    history.pushState({}, "", "/kb/two/review?queue=conflicts");
    dispatchEvent(new PopStateEvent("popstate"));
  });
  await page.waitForURL(/\/kb\/two\/review/);
  await page.waitForTimeout(1_000);
  assert.equal(await page.getByText("Alice").count(), 0);
});

const deploymentEntry = providerEntry({
  imports: "import { DeploymentAdmin } from '/src/pages/Settings.tsx';",
  element: "React.createElement(DeploymentAdmin)",
});
const ssoEntry = providerEntry({
  imports: "import { SsoAdmin } from '/src/pages/Sso.tsx';",
  element: "React.createElement(SsoAdmin)",
});
const identitiesPath = "/api/v1/admin/oidc/identities";
const ssoReplies = (identities) => (route, pathname) => {
  if (pathname === "/api/v1/auth/oidc/status") return { json: { enabled: true, password_login: true } };
  if (pathname === identitiesPath) return identities();
};

test("Deployment shows a loading state and no registration or worker fields while the deployment GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, deploymentEntry, "/host/deployment", (route, pathname) =>
    pathname === "/api/v1/admin/deployment" ? hang() : undefined);
  await page.locator(".u-skel").first().waitFor({ state: "attached" });
  assert.equal(await page.getByText("Allow self-registration").count(), 0);
  assert.equal(await page.locator("input[type=number]").count(), 0);
});

test("Deployment shows a Retry button and no registration or worker fields when the deployment GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, deploymentEntry, "/host/deployment", (route, pathname) =>
    pathname === "/api/v1/admin/deployment" ? { status: 500, json: { error: "Deployment is unavailable" } } : undefined);
  await page.getByRole("button", { name: "Retry" }).waitFor();
  assert.equal(await page.getByText("Allow self-registration").count(), 0);
  assert.equal(await page.locator("input[type=number]").count(), 0);
});

test("SSO shows a loading state and no Nobody has linked text while the identities GET hangs", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, ssoEntry, "/host/sso", ssoReplies(hang));
  await loadingState(page).waitFor();
  assert.equal(await page.getByText("Nobody has linked an identity yet.").count(), 0);
});

test("SSO shows a Retry button and no Nobody has linked text when the identities GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, ssoEntry, "/host/sso", ssoReplies(() => ({ status: 500, json: { error: "Identities are unavailable" } })));
  await page.getByRole("button", { name: "Retry" }).waitFor();
  assert.equal(await page.getByText("Nobody has linked an identity yet.").count(), 0);
});
