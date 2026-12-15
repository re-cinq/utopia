import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });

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
const alignmentRuleOf = (id, subject) => ({
  kind: "rule", id, trigger: "phrase", phrase: subject, subject_class: "Person", object_class: "Company", object_is_value: false,
  property: "worksAt", property_label: "works at", reading: null, statement_count: 1, examples: [], votes: null,
  decided_at: "2026-12-01T00:00:00Z",
});
const alignmentKindWordOf = (id, subject) => ({
  kind: "kind_word", kind_word: id, words: [subject], examples: [], phrases: [], entity_count: 1, votes: null,
  decided_at: "2026-12-01T00:00:00Z",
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
  { name: "alignment rule", queue: "alignment", item: alignmentRuleOf, buttons: ["Yes, approve the rule", "No"], path: (id) => `/review/alignment/rules/${id}` },
  { name: "alignment kind word", queue: "alignment", item: alignmentKindWordOf, buttons: ["None fits, keep the words"], wordsOwnConflict: true, path: (id) => `/review/alignment/kind-words/${id}` },
  { queue: "agent", item: agentOf, buttons: ["Keep separate", "Merge"], path: (id) => `/review/agent/${id}` },
];

async function openQueue(t, { queue, items, railLabel, refusal = null }) {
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
      if (refusal) return route.fulfill({ status: 409, json: { error: refusal } });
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

const idOf = (item) => item.id ?? item.kind_word;

for (const { queue, name = queue, item, buttons, path, railLabel } of tiers) {
  const [first, second] = [item(`${name.replaceAll(" ", "-")}-1`, "Alice"), item(`${name.replaceAll(" ", "-")}-2`, "Bob")];
  test(`Review ${name} row ${idOf(first)} stays disabled and acted on once when ${idOf(second)} is acted on while ${idOf(first)} is still pending`, { timeout: 45_000 }, async (t) => {
    const { page, errors, actions } = await openQueue(t, { queue, items: [first, second], railLabel });
    const [action, ...siblings] = buttons;
    const rowOf = (subject) => page.locator("div.glass").filter({ hasText: subject })
      .filter({ has: page.getByRole("button", { name: action, exact: true }) }).last();
    const [alice, bob] = [rowOf("Alice"), rowOf("Bob")];
    await bob.waitFor();
    const actedOn = (id) => page.waitForResponse((response) =>
      response.request().method() === "POST" && response.url().endsWith(path(id)));
    const responses = Promise.all([actedOn(idOf(first)), actedOn(idOf(second))]);
    await alice.getByRole("button", { name: action, exact: true }).click();
    await bob.getByRole("button", { name: action, exact: true }).click();
    await alice.getByRole("button", { name: action, exact: true }).and(page.locator(":disabled")).waitFor();
    await page.waitForTimeout(200);
    const disabled = await Promise.all([action, ...siblings].map((name) => alice.getByRole("button", { name, exact: true }).isDisabled()));
    assert.deepEqual(disabled, buttons.map(() => true));
    const spinners = await Promise.all([action, ...siblings].map((name) => alice.getByRole("button", { name, exact: true }).locator("svg.animate-spin").count()));
    assert.deepEqual(spinners, buttons.map((_, index) => (index === 0 ? 1 : 0)));
    await responses;
    assert.deepEqual(actions.sort(), [path(idOf(first)), path(idOf(second))].sort());
    assert.deepEqual(errors, []);
  });
}

// A kind-word 409 is deliberately re-worded (alignmentErrorMessage), so it does not show the server's text
for (const { queue, name = queue, item, buttons, path, railLabel } of tiers.filter((tier) => !tier.wordsOwnConflict)) {
  const [action] = buttons;
  const refusal = `${name} already decided`;
  test(`Review ${name} ${action} shows "${refusal}" when the POST answers 409`, { timeout: 45_000 }, async (t) => {
    const row = item(`${name.replaceAll(" ", "-")}-1`, "Alice");
    const { page, errors } = await openQueue(t, { queue, items: [row], railLabel, refusal });
    const actionButton = page.locator("div.glass").filter({ hasText: "Alice" })
      .filter({ has: page.getByRole("button", { name: action, exact: true }) }).last()
      .getByRole("button", { name: action, exact: true });
    await actionButton.waitFor();
    await Promise.all([
      page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith(path(idOf(row)))),
      actionButton.click(),
    ]);
    await page.getByText(refusal, { exact: true }).waitFor();
    assert.deepEqual(errors, []);
  });
}

test("Review violations Run check shows \"violations already decided\" when the POST answers 409", { timeout: 45_000 }, async (t) => {
  const refusal = "violations already decided";
  const { page, errors } = await openQueue(t, { queue: "violations", items: [], refusal });
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/consistency/check")),
    page.getByRole("button", { name: "Run check", exact: true }).click(),
  ]);
  await page.getByText(refusal, { exact: true }).waitFor();
  assert.deepEqual(errors, []);
});
