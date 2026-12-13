import assert from "node:assert/strict";
import test from "node:test";
import { providerEntry, launchPage } from "./support/page-harness.mjs";

const entry = providerEntry({
  imports: `import { createRouter, createRootRoute, createRoute, RouterProvider, Outlet } from '@tanstack/react-router';
import { EntityHistory } from '/src/pages/EntityHistory.tsx';`,
  setup: `const Host = () => React.createElement(EntityHistory, { kbId: 'one', entityId: 'ent-1' });
const parent = createRootRoute({ component: Outlet });
const kb = createRoute({ getParentRoute: () => parent, path: '/kb/$kbId', component: Host });
const router = createRouter({ routeTree: parent.addChildren([kb]) });`,
  element: "React.createElement(RouterProvider, { router })",
});

const eventOf = (predicate, object) => ({
  fact_id: `fact-${predicate}`, at: "2026-12-01T10:00:00Z", kind: "asserted", direction: "out",
  predicate_label: predicate, other_name: object, object_value: null, valid_from: null, valid_to: null,
  valid_from_precision: null, valid_to_precision: null, confidence: 0.9, actor_name: "Eve", action: null,
  document_id: null, filename: null, quote: null, from_type_label: null, to_type_label: null,
});
const pageTwoDelayMs = 1_500;

test("Entity history keeps page 1's Acme event and shows no Loading text while page 2's GET is delayed 1.5s", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [
      { id: "one", name: "one", workspace_id: "ws", my_role: "owner" },
    ] });
    if (pathname !== "/api/v1/kbs/one/entities/ent-1/history") return route.fulfill({ json: {} });
    if (searchParams.get("page") === "0") return route.fulfill({ json: { total: 25, events: [eventOf("works at", "Acme")] } });
    await new Promise((resolve) => setTimeout(resolve, pageTwoDelayMs));
    return route.fulfill({ json: { total: 25, events: [eventOf("works at", "Globex")] } }).catch(() => {});
  });
  await open("/kb/one");
  await page.getByText("Acme").waitFor();
  // The Pager's icon buttons have no accessible name; the chevron icon is the only handle on the next button
  const pageTwoRequest = page.waitForRequest((request) => new URL(request.url()).searchParams.get("page") === "1");
  await page.getByRole("button", { name: "Next page", exact: true }).click();
  await pageTwoRequest;
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => resolve())));
  assert.equal(await page.getByText("Acme").count(), 1);
  assert.equal(await page.getByText("Loading…").count(), 0);
});
