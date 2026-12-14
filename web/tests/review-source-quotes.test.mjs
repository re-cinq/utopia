import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });

const emptyCounts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 0,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 0, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};

const source = {
  quote: "We run on **Azure**.",
  filename: "adr.md",
  document_id: "doc-adr",
  chunk_id: "chunk-9",
};
const expectedSource = { sentence: "We run on Azure.", bold: ["Azure"], hasStars: false, pathname: "/kb/one/doc/doc-adr", chunk: "chunk-9", hasQuote: true };

const factWith = (example) => ({
  id: "fact-1", subject_name: "Alice", predicate_label: "works at", object_name: "Acme", valid_from: null, valid_to: null,
  confidence: 0.4, evidence_count: 1, quote: null, example,
});
const pending = {
  id: "pending-1", subject_id: "alice", subject_name: "Alice", predicate_id: null, predicate_label: "works at",
  proposed_predicate: null, phrase: null, qualifiers: null, time_words: null, object_id: null, object_name: "Acme",
  object_value: null, valid_from: null, valid_to: null, confidence: 0.9, chunk_id: source.chunk_id,
  document_id: source.document_id, filename: source.filename, quote: source.quote, proposed_by: null,
  proposed_by_name: null, proposed_token_name: null, created_at: "2026-12-01T00:00:00Z",
};
const errata = {
  id: "errata-1", document_id: source.document_id, document: source.filename, chunk_id: source.chunk_id,
  action: "retract", flag: null, fact_id: "errata-fact", proposed: null, reason: "wrong date", quote: source.quote,
  detail: null, created_at: "2026-12-01T00:00:00Z",
};
const phraseWith = (examples) => ({
  kind: "phrase", id: "phrase-1", phrase: "runs on", subject_class: "Person", object_class: "Company", object_is_value: false,
  statement_count: 1, examples, votes: null, decided_at: "2026-12-01T00:00:00Z", bound_to: null, direction: null,
});
const rule = {
  kind: "rule", id: "rule-1", trigger: "phrase", phrase: "runs on", subject_class: "Person", object_class: "Company",
  object_is_value: false, property: "worksAt", property_label: "works at", reading: null, statement_count: 1,
  examples: [{ statement: "Alice runs on Azure", source }], votes: null, decided_at: "2026-12-01T00:00:00Z",
};
const kindWord = {
  kind: "kind_word", kind_word: "cloud", words: ["cloud"], examples: [{ name: "Azure", source }], phrases: [],
  entity_count: 1, votes: null, decided_at: "2026-12-01T00:00:00Z",
};

async function openQueue(t, { queue, item }) {
  const { page, open } = await launchPage(t, entry);
  const errors = [];
  const counts = { ...emptyCounts, [queue]: 1 };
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
    if (pathname === "/api/v1/kbs/one/review") {
      const requested = new URL(route.request().url()).searchParams.get("queue");
      return route.fulfill({ json: { counts, queue: requested, items: requested === queue ? [item] : [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/review?queue=${queue}`);
  return { page, errors };
}

async function shownSource(page, filename) {
  const link = page.getByRole("link", { name: new RegExp(filename.replace(".", "\\.")) });
  await link.waitFor();
  const card = page.locator("div.glass").filter({ has: link }).last();
  const href = new URL(await link.getAttribute("href"), "http://localhost");
  const text = await card.textContent();
  return {
    sentence: text.includes("“We run on Azure.”") ? "We run on Azure." : text,
    bold: await card.locator("strong").allTextContents(),
    hasStars: text.includes("**"),
    pathname: href.pathname,
    chunk: href.searchParams.get("chunk"),
    hasQuote: Boolean(href.searchParams.get("quote")),
  };
}

const cards = [
  { name: "Low confidence", queue: "lowconf", item: factWith(source) },
  { name: "Unconfirmed", queue: "unconfirmed", item: factWith(source) },
  { name: "Pending", queue: "pending", item: pending },
  { name: "Errata", queue: "errata", item: errata },
  { name: "Phrase", queue: "alignment", item: phraseWith([{ statement: "Alice runs on Azure", source }]) },
  { name: "Rule", queue: "alignment", item: rule },
  { name: "Kind word", queue: "alignment", item: kindWord },
];

for (const { name, queue, item } of cards) {
  test(`${name} card shows 'We run on Azure.' in bold Azure with a link to adr.md`, { timeout: 45_000 }, async (t) => {
    const { page, errors } = await openQueue(t, { queue, item });
    assert.deepEqual(await shownSource(page, "adr.md"), expectedSource);
    assert.deepEqual(errors, []);
  });
}

test("Phrase card shows 'Alice runs on Azure' and no passage link when the example has no source", { timeout: 45_000 }, async (t) => {
  const { page, errors } = await openQueue(t, {
    queue: "alignment", item: phraseWith([{ statement: "Alice runs on Azure", source: null }]),
  });
  await page.getByText("Alice runs on Azure").waitFor();
  assert.equal(await page.locator('a[href*="/doc/"]').count(), 0);
  assert.deepEqual(errors, []);
});

for (const { name, queue } of [{ name: "Low confidence", queue: "lowconf" }, { name: "Unconfirmed", queue: "unconfirmed" }]) {
  test(`${name} card shows 'We run on Azure.' once when the fact carries both its quote and its source`, { timeout: 45_000 }, async (t) => {
    const { page, errors } = await openQueue(t, { queue, item: { ...factWith(source), quote: source.quote } });
    const link = page.getByRole("link", { name: /adr\.md/ });
    await link.waitFor();
    const text = await page.locator("div.glass").filter({ has: link }).last().textContent();
    assert.deepEqual({ shown: text.split("We run on").length - 1, errors }, { shown: 1, errors: [] });
  });
}
