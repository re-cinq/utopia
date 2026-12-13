import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"] });

const counts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 0,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};

test("Decisions tier shows History is unavailable in an alert and no empty text when the history GET fails with 500", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [
      { id: "one", name: "one", workspace_id: "ws", my_role: "owner" },
    ] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (pathname === "/api/v1/kbs/one/review/history") {
      return route.fulfill({ status: 500, json: { error: "History is unavailable" } });
    }
    if (pathname === "/api/v1/kbs/one/review") {
      return route.fulfill({ json: { counts, queue: "pending", items: [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/review?queue=pending`);
  await page.getByRole("button", { name: "Decisions", exact: true }).waitFor();
  await page.getByRole("button", { name: "Decisions", exact: true }).click();
  await page.getByRole("alert").getByText("History is unavailable").waitFor();
  assert.equal(await page.getByText("No decisions recorded yet.").count(), 0);
});

test("Decisions tier keeps page 1's Alpha row and shows no Loading text while page 2's history GET is delayed 1.5s", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  const eventOf = (id, left, right) => ({
    id, action: "review.merge", target_kind: "review", target_id: null, detail: { left, right },
    actor_name: "Eve", created_at: "2026-12-01T00:00:00Z",
  });
  await page.route("**/api/**", async (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [
      { id: "one", name: "one", workspace_id: "ws", my_role: "owner" },
    ] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (pathname === "/api/v1/kbs/one/review/history") {
      if (searchParams.get("page") === "0") return route.fulfill({ json: { total: 25, events: [eventOf("e-1", "Alpha", "Beta")] } });
      await new Promise((resolve) => setTimeout(resolve, 1_500));
      return route.fulfill({ json: { total: 25, events: [eventOf("e-21", "Gamma", "Delta")] } }).catch(() => {});
    }
    if (pathname === "/api/v1/kbs/one/review") {
      return route.fulfill({ json: { counts, queue: "pending", items: [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/review?queue=pending`);
  await page.getByRole("button", { name: "Decisions", exact: true }).click();
  await page.getByText("Alpha ≟ Beta").waitFor();
  // The Pager's icon buttons have no accessible name; the chevron icon is the only handle on the next button
  const pageTwoRequest = page.waitForRequest((request) => new URL(request.url()).searchParams.get("page") === "1"
    && request.url().includes("/review/history"));
  await page.getByRole("button", { name: "Next page", exact: true }).click();
  await pageTwoRequest;
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => resolve())));
  assert.equal(await page.getByText("Alpha ≟ Beta").count(), 1);
  assert.equal(await page.getByText("Loading…").count(), 0);
});
