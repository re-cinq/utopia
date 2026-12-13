import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"] });

const counts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 2,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};
const conflictOf = (id, subject) => ({
  id,
  reason: "simultaneous",
  created_at: "2026-12-01T00:00:00Z",
  predicate_label: "works at",
  old_fact_id: `${id}-old`,
  old_subject: subject,
  old_object: "Acme",
  old_valid_from: null,
  old_valid_from_precision: null,
  new_fact_id: `${id}-new`,
  new_subject: subject,
  new_object: "Globex",
  new_valid_from: "2026-01-01T00:00:00Z",
  new_valid_from_precision: "day",
  new_confidence: 0.8,
});
const conflicts = [conflictOf("conflict-1", "Alice"), conflictOf("conflict-2", "Bob")];
const actionDelayMs = 1_500;

async function openConflicts(t) {
  const { page, open } = await launchPage(t, entry);
  const errors = [];
  const actions = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [
      { id: "one", name: "one", workspace_id: "ws", my_role: "owner" },
    ] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (route.request().method() === "POST" && pathname.startsWith("/api/v1/kbs/one/conflicts/")) {
      actions.push({ pathname, body: route.request().postDataJSON() });
      await new Promise((resolve) => setTimeout(resolve, actionDelayMs));
      return route.fulfill({ json: { ok: true } });
    }
    if (pathname === "/api/v1/kbs/one/review") {
      return route.fulfill({ json: { counts, queue: "conflicts", items: conflicts } });
    }
    return route.fulfill({ json: {} });
  });
  const url = `/kb/one/review?queue=conflicts`;
  await open(url);
  return { page, errors, actions };
}

test("Conflict row conflict-1 stays disabled and acted on once when conflict-2 is kept while conflict-1 is still pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, actions } = await openConflicts(t);
  const rowOf = (subject) => page.locator("div.glass").filter({ hasText: subject })
    .filter({ has: page.getByRole("button", { name: "Keep both", exact: true }) }).last();
  const alice = rowOf("Alice");
  const bob = rowOf("Bob");
  await bob.waitFor();
  const actedOn = (id) => page.waitForResponse((response) =>
    response.request().method() === "POST" && response.url().endsWith(`/conflicts/${id}`));
  const responses = Promise.all([actedOn("conflict-1"), actedOn("conflict-2")]);
  await alice.getByRole("button", { name: "Keep both", exact: true }).click();
  await bob.getByRole("button", { name: "Keep both", exact: true }).click();
  await page.waitForFunction(() => [...document.querySelectorAll("button")]
    .some((button) => button.textContent.trim() === "Keep both" && button.disabled));
  await page.waitForTimeout(200);
  assert.deepEqual(
    [
      await alice.getByRole("button", { name: "Keep both", exact: true }).isDisabled(),
      await alice.getByRole("button", { name: "Reject new", exact: true }).isDisabled(),
    ],
    [true, true],
  );
  await responses;
  assert.deepEqual(actions.map((action) => action.pathname).sort(), [
    "/api/v1/kbs/one/conflicts/conflict-1",
    "/api/v1/kbs/one/conflicts/conflict-2",
  ]);
  assert.deepEqual(errors, []);
});
