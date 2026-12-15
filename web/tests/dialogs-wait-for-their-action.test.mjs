import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage, providerEntry } from "./support/page-harness.mjs";

const rulesEntry = providerEntry({
  imports: "import { RulesPanel } from '/src/pages/RulesPanel.tsx';",
  setup: `const Host = () => React.createElement(RulesPanel, { kbId: 'one', classes: [], attributes: [], relations: [], onError: () => {} });`,
  element: "React.createElement(Host)",
});
const settingsEntry = kbRouteEntry({ component: "KbSettings", module: "/src/pages/KbSettings.tsx", path: "settings", toasts: true });

const rule = {
  id: "rule-1", name: "Veteran rule", subject_type_id: "t1", subject_label: "Person", conclusion: "typing",
  conclude_type_id: "t2", conclude_type_label: "Veteran", conclude_predicate_label: null,
  conditions: [], enabled: true, derived_count: 0, capped: 0, version: 1,
};
const kbDetail = {
  id: "one", workspace_id: "ws", name: "one", kind: "general", description: null,
  visibility: "restricted", is_default: false, auto_extend_ontology: false,
  materialize_inferences: false, auto_type_resolution: false, governance: false,
  governance_since: null, inference_interval_minutes: 60, last_inference_at: null,
  ontology_lang: "en", my_role: "owner",
};
const ada = { id: "u-2", email: "ada@example.com", display_name: "Ada" };
const hangMs = 2_500;
const never = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function openRuleDeletion(t, deleteReply) {
  const { page, open } = await launchPage(t, rulesEntry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/kbs/one/rules" && method === "GET") return route.fulfill({ json: { rules: [rule] } });
    if (pathname === "/api/v1/kbs/one/rules/rule-1" && method === "DELETE") return deleteReply(route);
    return route.fulfill({ json: {} });
  });
  await open("/host/rules");
  await page.getByRole("button", { name: "Delete", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Delete", exact: true }).click();
  return { page, dialog };
}

async function openMemberAddition(t, addReply) {
  const { page, open } = await launchPage(t, settingsEntry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbDetail] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbDetail });
    if (pathname === "/api/v1/kbs/one/jobs/failed") return route.fulfill({ json: { failed: 0 } });
    if (pathname === "/api/v1/users") return route.fulfill({ json: [ada] });
    if (pathname === "/api/v1/kbs/one/members" && method === "GET") return route.fulfill({ json: { members: [] } });
    if (pathname === "/api/v1/kbs/one/members/u-2" && method === "PUT") return addReply(route);
    return route.fulfill({ status: 404, json: { error: `unexpected ${method} ${pathname}` } });
  });
  await open("/kb/one/settings");
  await page.getByRole("button", { name: "Members", exact: true }).click();
  await page.getByRole("button", { name: "Add member", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("combobox").first().click();
  await page.getByRole("option", { name: /Ada/ }).click();
  const save = dialog.getByRole("button", { name: "Add", exact: true });
  await save.click();
  return { page, dialog, save };
}

test("Rule deletion dialog stays open with a busy Delete button while the DELETE for Veteran rule is pending", { timeout: 45_000 }, async (t) => {
  const { dialog } = await openRuleDeletion(t, async (route) => {
    await never(hangMs);
    return route.fulfill({ json: { ok: true } }).catch(() => {});
  });
  const confirm = dialog.getByRole("button", { name: "Delete", exact: true });
  await confirm.waitFor({ timeout: 1_000 });
  assert.equal(await confirm.getAttribute("aria-busy"), "true");
  assert.equal(await confirm.isDisabled(), true);
  assert.equal(await confirm.locator("svg.animate-spin").count(), 1);
});

test("Rule deletion dialog closes when the DELETE for Veteran rule answers 200", { timeout: 45_000 }, async (t) => {
  const { dialog } = await openRuleDeletion(t, (route) => route.fulfill({ json: { ok: true } }));
  await dialog.waitFor({ state: "hidden", timeout: 5_000 });
});

test("Add member dialog stays open with a busy Add button while the PUT for Ada is pending", { timeout: 45_000 }, async (t) => {
  const { page, dialog, save } = await openMemberAddition(t, async (route) => {
    await never(hangMs);
    return route.fulfill({ json: { ok: true } }).catch(() => {});
  });
  await dialog.waitFor({ timeout: 1_000 });
  await save.and(page.locator('[aria-busy="true"]')).waitFor({ timeout: 1_000 });
  assert.equal(await save.getAttribute("aria-busy"), "true");
  assert.equal(await save.isDisabled(), true);
  assert.equal(await save.locator("svg.animate-spin").count(), 1);
});

test("Add member dialog stays open when the PUT for Ada answers 500", { timeout: 45_000 }, async (t) => {
  const { page, dialog } = await openMemberAddition(t, (route) =>
    route.fulfill({ status: 500, json: { error: "Could not add" } }));
  await page.getByText("Could not add").waitFor();
  assert.equal(await dialog.isVisible(), true);
});
