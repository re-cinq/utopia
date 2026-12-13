import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"] });

const emptyCounts = {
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
const actionDelayMs = 1_500;

const factOf = (id, subject) => ({
  id, subject_name: subject, predicate_label: "works at", object_name: "Acme", valid_from: null, valid_to: null,
  confidence: 0.4, evidence_count: 1, quote: null,
});
const pendingOf = (id, subject) => ({
  id, subject_id: `${id}-subject`, subject_name: subject, predicate_id: null, predicate_label: "works at",
  proposed_predicate: null, phrase: null, qualifiers: null, time_words: null, object_id: null, object_name: "Acme",
  object_value: null, valid_from: null, valid_to: null, confidence: 0.9, chunk_id: `${id}-chunk`,
  quote: `${subject} works at Acme`, proposed_by: null, proposed_by_name: null, proposed_token_name: null,
  created_at: "2026-12-01T00:00:00Z",
});
const violationOf = (id, subject) => ({
  id, kind: "self_loop", predicate: "reports to", left_fact: `${id}-fact`, left_text: `${subject} reports to ${subject}`,
  right_fact: `${id}-fact`, right_text: `${subject} reports to ${subject}`, path_len: 0, detected_at: "2026-12-01T00:00:00Z",
  detail: {}, hint: null, path: [],
});
const defectOf = (id, subject) => ({
  id, kind: "subclass_cycle", subject_label: subject, other_label: null, path_labels: [subject],
  detected_at: "2026-12-01T00:00:00Z", detail: {},
});
const errataOf = (id, document) => ({
  id, document_id: `${id}-doc`, document, action: "retract", flag: null, fact_id: `${id}-fact`, proposed: null,
  reason: "wrong date", quote: null, detail: null, created_at: "2026-12-01T00:00:00Z",
});
const mergeOf = (id, source) => ({
  id, source_name: source, target_name: "Acme Corp", merged_by_name: "Eve", reason: null,
  created_at: "2026-12-01T00:00:00Z", reverted_at: null,
});
const agentOf = (id, left) => ({
  id, run_id: "run-1", target_kind: "review", target_id: `${id}-target`, action: "merge", confidence: 0.8, reason: null,
  precedents: [], status: "proposed", merge_id: null, question: null, trace: [], calls: 1,
  created_at: "2026-12-01T00:00:00Z", decided_at: null, decided_by_name: null, left, right: "Acme",
});

const tiers = [
  { queue: "conflicts", item: conflictOf, buttons: ["Keep both", "Reject new"], path: (id) => `/conflicts/${id}` },
  { queue: "lowconf", item: factOf, buttons: ["Confirm", "Reject"], path: (id) => `/facts/${id}/confirm` },
  { queue: "unconfirmed", item: factOf, buttons: ["Reject"], path: (id) => `/facts/${id}/reject` },
  { queue: "pending", item: pendingOf, buttons: ["Confirm", "Reject"], path: (id) => `/review/pending/${id}` },
  { queue: "violations", item: violationOf, buttons: ["Both are right", "Axiom is wrong", "Data is wrong"], path: (id) => `/review/violations/${id}` },
  { queue: "defects", item: defectOf, buttons: ["Leave it", "I fixed the ontology"], path: (id) => `/review/defects/${id}` },
  { queue: "errata", item: errataOf, buttons: ["Apply", "Reject"], path: (id) => `/review/errata/${id}` },
  { queue: "merges", item: mergeOf, buttons: ["Revert"], path: (id) => `/merges/${id}/revert`, railLabel: "Merges" },
  { queue: "agent", item: agentOf, buttons: ["Keep separate", "Merge"], path: (id) => `/review/agent/${id}` },
];

async function openQueue(t, { queue, items, railLabel }) {
  const { page, open } = await launchPage(t, entry);
  const errors = [];
  const actions = [];
  const counts = { ...emptyCounts, [queue]: items.length, agent_rows: items.length };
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
    if (route.request().method() === "POST" && pathname.startsWith("/api/v1/kbs/one/")) {
      actions.push(pathname.replace("/api/v1/kbs/one", ""));
      await new Promise((resolve) => setTimeout(resolve, actionDelayMs));
      return route.fulfill({ json: { ok: true } }).catch(() => {});
    }
    if (pathname === "/api/v1/kbs/one/review") {
      const requested = new URL(route.request().url()).searchParams.get("queue");
      return route.fulfill({ json: { counts, queue: requested, items: requested === queue ? items : [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/review?queue=${railLabel ? "defects" : queue}`);
  if (railLabel) await page.getByRole("button", { name: new RegExp(`^${railLabel}`) }).click();
  return { page, errors, actions };
}

for (const { queue, item, buttons, path, railLabel } of tiers) {
  const [first, second] = [item(`${queue}-1`, "Alice"), item(`${queue}-2`, "Bob")];
  test(`Review ${queue} row ${first.id} stays disabled and acted on once when ${second.id} is acted on while ${first.id} is still pending`, { timeout: 45_000 }, async (t) => {
    const { page, errors, actions } = await openQueue(t, { queue, items: [first, second], railLabel });
    const [action, ...siblings] = buttons;
    const rowOf = (subject) => page.locator("div.glass").filter({ hasText: subject })
      .filter({ has: page.getByRole("button", { name: action, exact: true }) }).last();
    const [alice, bob] = [rowOf("Alice"), rowOf("Bob")];
    await bob.waitFor();
    const actedOn = (id) => page.waitForResponse((response) =>
      response.request().method() === "POST" && response.url().endsWith(path(id)));
    const responses = Promise.all([actedOn(first.id), actedOn(second.id)]);
    await alice.getByRole("button", { name: action, exact: true }).click();
    await bob.getByRole("button", { name: action, exact: true }).click();
    await alice.getByRole("button", { name: action, exact: true }).and(page.locator(":disabled")).waitFor();
    await page.waitForTimeout(200);
    const disabled = await Promise.all([action, ...siblings].map((name) => alice.getByRole("button", { name, exact: true }).isDisabled()));
    assert.deepEqual(disabled, buttons.map(() => true));
    await responses;
    assert.deepEqual(actions.sort(), [path(first.id), path(second.id)].sort());
    assert.deepEqual(errors, []);
  });
}
