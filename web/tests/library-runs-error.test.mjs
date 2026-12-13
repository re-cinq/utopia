import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Library", module: "/src/pages/Library.tsx", path: "library", searchKeys: ["src"] });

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

const source = {
  id: "src1", kind: "api", name: "Push feed", config: null, icon: null, sync_interval_minutes: null, sync_cron: null,
  decay: null, last_sync_at: null, last_sync_status: "never", last_sync_error: null, last_sync_added: 0,
  sync_checkpoint: null, doc_count: 0, missing_count: 0, rss_full_content: null,
};

test("Library history shows the Runs are unavailable alert and no noRuns text when the runs GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/library?src=src1", async (route, pathname) => {
    if (pathname === "/api/v1/kbs/one/sources") return { json: { sources: [source] } };
    if (pathname === "/api/v1/kbs/one/sources/src1/runs") {
      return { status: 500, json: { error: "Runs are unavailable" } };
    }
  });
  await Promise.all([
    page.waitForResponse((response) => response.url().endsWith("/sources/src1/runs")),
    page.getByRole("button", { name: "History" }).click(),
  ]);
  await page.getByRole("alert").getByText("Runs are unavailable").waitFor();
  assert.equal(await page.getByText("No syncs recorded yet.").count(), 0);
});
