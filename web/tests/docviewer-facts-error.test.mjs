import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "DocViewer", module: "/src/pages/DocViewer.tsx", path: "doc/$docId", searchKeys: ["src"] });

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

const document = {
  id: "doc1", kb_id: "one", source_id: null, filename: "report.md", mime: "text/markdown", size_bytes: 10,
  status: "ready", graph_status: "done", error: null, graph_error: null, chunk_count: 1, tags: [],
  missing_since: null, deleted_at: null, purged_at: null, reader_needed: null, created_at: "2026-01-01T00:00:00Z",
  doc_time: null, doc_time_source: "none",
};
const chunk = { id: "chunk1", seq: 0, text: "Alpha text", origin: "stated", origin_model: null, anchor: null };

test("DocViewer shows the Facts are unavailable alert when the extractions GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/doc/doc1", async (route, pathname) => {
    if (pathname === "/api/v1/documents/doc1") return { json: { document, chunks: [chunk] } };
    if (pathname === "/api/v1/documents/doc1/extractions") {
      return { status: 500, json: { error: "Facts are unavailable" } };
    }
  });
  await page.getByText("Alpha text").waitFor();
  await page.getByRole("alert").getByText("Facts are unavailable").waitFor();
});
