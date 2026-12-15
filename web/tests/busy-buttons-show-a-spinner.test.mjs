import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });

const counts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 1,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};
const conflict = {
  id: "conflict-1", reason: "simultaneous", created_at: "2026-12-01T00:00:00Z", predicate_label: "works at",
  old_fact_id: "old", old_subject: "Alice", old_object: "Acme", old_valid_from: null, old_valid_from_precision: null,
  new_fact_id: "new", new_subject: "Alice", new_object: "Globex", new_valid_from: "2026-01-01T00:00:00Z",
  new_valid_from_precision: "day", new_confidence: 0.8,
};

test("Review conflict Reject new button is disabled, aria-busy and shows a spinner while its POST hangs", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [{ id: "one", name: "one", workspace_id: "ws", my_role: "owner" }] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (route.request().method() === "POST" && pathname.startsWith("/api/v1/kbs/one/")) return;
    if (pathname === "/api/v1/kbs/one/review") {
      const queue = searchParams.get("queue");
      return route.fulfill({ json: { counts, queue, items: queue === "conflicts" ? [conflict] : [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open("/kb/one/review?queue=conflicts");
  const reject = page.getByRole("button", { name: "Reject new", exact: true });
  await reject.click();
  await page.waitForTimeout(300);
  const state = {
    ariaBusy: await reject.getAttribute("aria-busy"),
    disabled: await reject.isDisabled(),
    spinners: await reject.locator("svg.animate-spin").count(),
  };
  assert.deepEqual(state, { ariaBusy: "true", disabled: true, spinners: 1 });
});
