import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Mappings", module: "/src/pages/Mappings.tsx", path: "mappings", searchKeys: ["src"] });

const kbRecord = { id: "one", name: "one", workspace_id: "ws", my_role: "owner", visibility: "open", description: "", is_default: false };

async function openPage(t, url, handle) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbRecord] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kbRecord });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    const reply = await handle(route, pathname);
    return route.fulfill(reply ?? { json: {} }).catch(() => {});
  });
  await open(`${url}`);
  return page;
}

const concept = {
  id: "m1", concept_id: "c1", concept_name: "Revenue", source: "warehouse", table_name: "sales", expr: "sum(amount)",
  sql: null, unit: null, summary: null, derived: false, status: "proposed",
};
const counts = { proposed: 1, confirmed: 0, rejected: 0 };
const nextPageDelayMs = 1_500;

test("Mappings keeps the Revenue row and shows no Loading status while the searched page is pending", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/mappings", async (route, pathname) => {
    if (pathname !== "/api/v1/kbs/one/mappings") return;
    const search = new URL(route.request().url()).searchParams.get("q");
    if (search) await new Promise((resolve) => setTimeout(resolve, nextPageDelayMs));
    return { json: { items: search ? [] : [concept], total: search ? 0 : 1, counts, last_run: null } };
  });
  const row = page.getByText("Revenue", { exact: true });
  await row.waitFor();
  await Promise.all([
    page.waitForRequest((request) => new URL(request.url()).searchParams.get("q") === "zzz"),
    page.getByPlaceholder("Search concept, source or table…").fill("zzz"),
  ]);
  assert.equal(await row.count(), 1);
  assert.equal(await page.getByRole("status").getByText("Loading…").count(), 0);
});
