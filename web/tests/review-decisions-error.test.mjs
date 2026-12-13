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
