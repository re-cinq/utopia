import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Review", module: "/src/pages/Review.tsx", path: "review", searchKeys: ["queue", "item"], toasts: true });

const counts = {
  pending: 0, duplicates: 0, duplicates_same_type: 0, duplicates_type_conflict: 0, conflicts: 0,
  unconfirmed: 0, lowconf: 0, mappings: 0, violations: 0, defects: 0, alignment: 1, errata: 0,
  merges: 0, agent: 0, agent_rows: 0, agent_running: false, agent_queue: 0,
};
const phraseItem = {
  kind: "phrase", id: "phrase-1", phrase: "is about", subject_class: "document", object_class: "runtime_platform",
  object_is_value: false, statement_count: 1, examples: [],
  votes: { first: { property: "about", direction: "forward", marks: "none" }, second: null },
  decided_at: "2026-12-01T00:00:00Z", bound_to: null, direction: null,
};
const aboutProperty = {
  id: "about-id", key: "about", label: "about", kind: "relation", temporal: "constant", domains: [], ranges: [], qualifiers: [],
};

const runsOnProperty = { ...aboutProperty, id: "runs-on-id", key: "runs_on", label: "runs on" };
const platformClass = { id: "platform-id", key: "runtime_platform", label: "runtime platform" };
const kindWordItem = {
  kind: "kind_word", kind_word: "platform", words: [], examples: [], phrases: [], entity_count: 1,
  votes: { first: "runtime_platform", second: null }, decided_at: "2026-12-01T00:00:00Z",
};
const ruleItem = {
  kind: "rule", id: "rule-1", trigger: "phrase", phrase: "is about", subject_class: "document", object_class: "runtime_platform",
  object_is_value: false, property: "about", property_label: "about", reading: null, statement_count: 1, examples: [],
  votes: null, decided_at: "2026-12-01T00:00:00Z",
};

async function openAlignmentCard(t, { item, filterText, entityTypes = [] }) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [{ id: "one", name: "one", workspace_id: "ws", my_role: "owner" }] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: { id: "one", name: "one", workspace_id: "ws", my_role: "owner" } });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    if (pathname === "/api/v1/kbs/one/ontology") return route.fulfill({ json: { entity_types: entityTypes, relation_types: [aboutProperty, runsOnProperty] } });
    if (pathname === "/api/v1/kbs/one/review") {
      const queue = searchParams.get("queue");
      return route.fulfill({ json: { counts, queue, items: queue === "alignment" ? [item] : [] } });
    }
    return route.fulfill({ json: {} });
  });
  await open("/kb/one/review?queue=alignment");
  const card = page.locator("div.glass").filter({ hasText: filterText }).last();
  await card.getByRole("button").first().waitFor();
  const lines = (await card.innerText()).split("\n");
  const buttons = await card.getByRole("button").allInnerTexts();
  const dropdown = await card.getByRole("combobox").allInnerTexts();
  return { lines, buttons, dropdown };
}

test("Review alignment phrase card asks what \"is about\" mean and offers Use \"about\" when one vote suggests about", { timeout: 45_000 }, async (t) => {
  const { lines, buttons } = await openAlignmentCard(t, { item: phraseItem, filterText: "is about" });
  const visible = {
    title: lines.find((line) => line.startsWith("What does")),
    votes: lines.find((line) => line.startsWith("The aligner")),
    decide: buttons.find((text) => text.startsWith("Use ")),
  };
  assert.deepEqual(visible, {
    title: "What does \"is about\" mean in these sentences?",
    votes: "The aligner suggested about",
    decide: "Use \"about\"",
  });
});

test("Review alignment phrase card reads The aligner was split: about or runs on when the votes are about and runs_on", { timeout: 45_000 }, async (t) => {
  const votes = {
    first: { property: "about", direction: "forward", marks: "none" },
    second: { property: "runs_on", direction: "forward", marks: "none" },
  };
  const { lines } = await openAlignmentCard(t, { item: { ...phraseItem, votes }, filterText: "is about" });
  const visible = {
    votes: lines.find((line) => line.startsWith("The aligner")),
    oldVotes: lines.find((line) => line.includes("Votes:")),
  };
  assert.deepEqual(visible, { votes: "The aligner was split: about or runs on", oldVotes: undefined });
});

test("Review alignment phrase card shows no votes line, nothing picked and None fits, keep the words when votes are null", { timeout: 45_000 }, async (t) => {
  const { lines, buttons, dropdown } = await openAlignmentCard(t, { item: { ...phraseItem, votes: null }, filterText: "is about" });
  const visible = {
    votes: lines.find((line) => line.startsWith("The aligner")),
    oldVotes: lines.find((line) => line.includes("Votes:")),
    dropdown,
    decide: buttons.find((text) => text.includes("None fits")),
  };
  assert.deepEqual(visible, { votes: undefined, oldVotes: undefined, dropdown: ["None fits"], decide: "None fits, keep the words" });
});

test("Review alignment kind-word card asks what kind of thing a platform is and offers Use \"runtime platform\" when the vote is runtime_platform", { timeout: 45_000 }, async (t) => {
  const { lines, buttons } = await openAlignmentCard(t, { item: kindWordItem, filterText: "platform", entityTypes: [platformClass] });
  const visible = {
    title: lines.find((line) => line.startsWith("What kind")),
    votes: lines.find((line) => line.startsWith("The aligner")),
    decide: buttons.find((text) => text.startsWith("Use ")),
  };
  assert.deepEqual(visible, {
    title: "What kind of thing is a \"platform\"?",
    votes: "The aligner suggested runtime platform",
    decide: "Use \"runtime platform\"",
  });
});

test("Review alignment rule card asks Do these sentences also mean about? with Yes, approve the rule and No for property about", { timeout: 45_000 }, async (t) => {
  const { lines, buttons } = await openAlignmentCard(t, { item: ruleItem, filterText: "is about" });
  const visible = {
    title: lines.find((line) => line.startsWith("Do these")),
    buttons,
  };
  assert.deepEqual(visible, {
    title: "Do these sentences also mean about?",
    buttons: ["Yes, approve the rule", "No"],
  });
});

test("Review alignment phrase card reads The aligner was split: about or about (reversed) when the votes differ only in direction", { timeout: 45_000 }, async (t) => {
  const votes = {
    first: { property: "about", direction: "forward", marks: "none" },
    second: { property: "about", direction: "reverse", marks: "none" },
  };
  const { lines } = await openAlignmentCard(t, { item: { ...phraseItem, votes }, filterText: "is about" });
  assert.equal(lines.find((line) => line.startsWith("The aligner")), "The aligner was split: about or about (reversed)");
});

test("Review alignment phrase card reads The aligner was split: about or about, a single date starts it when the votes differ only in what a date marks", { timeout: 45_000 }, async (t) => {
  const votes = {
    first: { property: "about", direction: "forward", marks: "none" },
    second: { property: "about", direction: "forward", marks: "start" },
  };
  const { lines } = await openAlignmentCard(t, { item: { ...phraseItem, votes }, filterText: "is about" });
  assert.equal(lines.find((line) => line.startsWith("The aligner")), "The aligner was split: about or about, a single date starts it");
});
