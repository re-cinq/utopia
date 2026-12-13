import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "KbSettings", module: "/src/pages/KbSettings.tsx", path: "settings", toasts: true });

const kbDetail = {
  id: "one", workspace_id: "ws", name: "one", kind: "general", description: null,
  visibility: "restricted", is_default: false, auto_extend_ontology: false,
  materialize_inferences: false, auto_type_resolution: false, governance: false,
  governance_since: null, inference_interval_minutes: 60, last_inference_at: null,
  ontology_lang: "en", my_role: "owner",
};
const otherMember = { user_id: "u-2", email: "ada@example.com", display_name: "Ada", role: "editor" };

async function openMembers(t, { membersReply, removeDelayMs = 0, refusal = null }) {
  const { page, open } = await launchPage(t, entry);
  const errors = [];
  const deletes = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    const method = route.request().method();
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbDetail] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbDetail });
    if (pathname === "/api/v1/kbs/one/jobs/failed") return route.fulfill({ json: { failed: 0 } });
    if (pathname === "/api/v1/users") return route.fulfill({ json: [] });
    if (pathname === "/api/v1/kbs/one/members" && method === "GET") return membersReply(route);
    if (refusal && (method === "DELETE" || method === "PUT") && pathname.startsWith("/api/v1/kbs/one/members/")) {
      return route.fulfill({ status: refusal.status, json: { error: refusal.error } });
    }
    if (method === "DELETE" && pathname.startsWith("/api/v1/kbs/one/members/")) {
      deletes.push({ method, pathname });
      if (removeDelayMs) await new Promise((resolve) => setTimeout(resolve, removeDelayMs));
      return route.fulfill({ json: { ok: true } });
    }
    return route.fulfill({ status: 404, json: { error: `unexpected ${method} ${pathname}` } });
  });
  await open(`/kb/one/settings`);
  await page.getByRole("button", { name: "Members", exact: true }).click();
  return { page, errors, deletes };
}

test("Members section shows Members are unavailable in an alert when the members GET fails with 500", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ status: 500, json: { error: "Members are unavailable" } }),
  });
  await page.getByRole("alert").getByText("Members are unavailable").waitFor();
});

test("Members section shows a loading status and no empty text while the members GET is delayed 3s", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      return route.fulfill({ json: { members: [] } }).catch(() => {});
    },
  });
  await page.getByRole("status").waitFor();
  assert.equal(await page.getByText("No per-KB roles set.").count(), 0);
});

test("Members records one DELETE for Ada when Remove is double-clicked while the removal is pending", { timeout: 45_000 }, async (t) => {
  const { page, errors, deletes } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ json: { members: [otherMember] } }),
    removeDelayMs: 1_500,
  });
  await page.getByText("ada@example.com").waitFor();
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "DELETE"),
    page.getByRole("button", { name: "Remove", exact: true }).dblclick(),
  ]);
  assert.equal(deletes.length, 1);
  assert.deepEqual(errors, []);
});

test("Members keeps Bob's Remove enabled and records one DELETE each for Ada and Bob when Bob is removed while Ada's removal is pending and keeps Ada's Remove disabled while both are pending", { timeout: 45_000 }, async (t) => {
  const bob = { user_id: "u-3", email: "bob@example.com", display_name: "Bob", role: "editor" };
  const { page, errors, deletes } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ json: { members: [otherMember, bob] } }),
    removeDelayMs: 1_500,
  });
  await page.getByText("bob@example.com").waitFor();
  const removeOf = (email) => page.getByRole("row").filter({ hasText: email }).getByRole("button", { name: "Remove", exact: true });
  const removedUser = (userId) => page.waitForResponse((response) =>
    response.request().method() === "DELETE" && response.url().endsWith(`/members/${userId}`));
  const responses = Promise.all([removedUser("u-2"), removedUser("u-3")]);
  await removeOf("ada@example.com").click();
  await removeOf("ada@example.com").and(page.locator(":disabled")).waitFor();
  assert.equal(await removeOf("bob@example.com").isEnabled(), true);
  await removeOf("bob@example.com").click();
  await removeOf("bob@example.com").and(page.locator(":disabled")).waitFor();
  assert.equal(await removeOf("ada@example.com").isDisabled(), true);
  await responses;
  assert.deepEqual(deletes.map((entry) => entry.pathname).sort(), [
    "/api/v1/kbs/one/members/u-2",
    "/api/v1/kbs/one/members/u-3",
  ]);
  assert.deepEqual(errors, []);
});

test("Members toast shows Cannot remove owner when the DELETE for Ada answers 400", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ json: { members: [otherMember] } }),
    refusal: { status: 400, error: "Cannot remove owner" },
  });
  await page.getByText("ada@example.com").waitFor();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await page.getByText("Cannot remove owner").waitFor();
});

test("Members toast shows Cannot demote owner when the PUT making Ada a viewer answers 400", { timeout: 45_000 }, async (t) => {
  const { page } = await openMembers(t, {
    membersReply: (route) => route.fulfill({ json: { members: [otherMember] } }),
    refusal: { status: 400, error: "Cannot demote owner" },
  });
  await page.getByText("ada@example.com").waitFor();
  const roleOfAda = page.getByRole("row").filter({ hasText: "ada@example.com" }).getByRole("button", { name: "Editor", exact: true });
  await roleOfAda.click();
  await roleOfAda.click();
  await page.getByRole("menuitemradio", { name: "Viewer", exact: true }).click();
  await page.getByText("Cannot demote owner").waitFor();
});
