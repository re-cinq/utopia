import assert from "node:assert/strict";
import test from "node:test";
import { providerEntry, launchPage } from "./support/page-harness.mjs";

const entry = providerEntry({
  imports: "import { RulesPanel } from '/src/pages/RulesPanel.tsx';",
  setup: `const Host = () => React.createElement(RulesPanel, { kbId: 'one', classes: [], attributes: [], relations: [], onError: () => {} });`,
  element: "React.createElement(Host)",
});

const rule = {
  id: "rule-1", name: "Veteran rule", subject_type_id: "t1", subject_label: "Person", conclusion: "typing",
  conclude_type_id: "t2", conclude_type_label: "Veteran", conclude_predicate_label: null,
  conditions: [], enabled: true, derived_count: 0, capped: 0, version: 1,
};
const updateDelayMs = 1_500;

test("Rule toggle sends one update for Veteran rule when double-clicked while the update is pending", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  const updates = [];
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/kbs/one/rules" && method === "GET") return route.fulfill({ json: { rules: [rule] } });
    if (pathname === "/api/v1/kbs/one/rules/rule-1" && method !== "GET") {
      updates.push({ method, body: route.request().postDataJSON() });
      await new Promise((resolve) => setTimeout(resolve, updateDelayMs));
      return route.fulfill({ json: { ok: true } }).catch(() => {});
    }
    return route.fulfill({ json: {} });
  });
  await open(`/host/rules`);
  const toggle = page.getByRole("button", { name: "On", exact: true });
  await toggle.waitFor();
  await Promise.all([
    page.waitForResponse((response) => response.url().endsWith("/rules/rule-1") && response.request().method() !== "GET"),
    toggle.dblclick(),
  ]);
  assert.equal(updates.length, 1);
});

test("Rule toggle sends rule-b's update when rule-b is toggled while rule-a's update is pending", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  const updates = [];
  const ruleA = { ...rule, id: "rule-a", name: "Veteran rule" };
  const ruleB = { ...rule, id: "rule-b", name: "Senior rule" };
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/kbs/one/rules" && method === "GET") return route.fulfill({ json: { rules: [ruleA, ruleB] } });
    if (/\/rules\/rule-[ab]$/.test(pathname) && method !== "GET") {
      updates.push({ pathname, body: route.request().postDataJSON() });
      await new Promise((resolve) => setTimeout(resolve, updateDelayMs));
      return route.fulfill({ json: { ok: true } }).catch(() => {});
    }
    return route.fulfill({ json: {} });
  });
  await open(`/host/rules`);
  const toggles = page.getByRole("button", { name: "On", exact: true });
  await toggles.nth(1).waitFor();
  const updated = (id) => page.waitForResponse((response) =>
    response.url().endsWith(`/rules/${id}`) && response.request().method() !== "GET");
  const responses = Promise.all([updated("rule-a"), updated("rule-b")]);
  await toggles.nth(0).click();
  await toggles.nth(1).click();
  await responses;
  assert.deepEqual(updates.map((update) => update.pathname).sort(), [
    "/api/v1/kbs/one/rules/rule-a",
    "/api/v1/kbs/one/rules/rule-b",
  ]);
});
