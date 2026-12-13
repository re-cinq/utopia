import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "Ontology", module: "/src/pages/Ontology.tsx", path: "ontology" });

const kb = { id: "one", name: "one", workspace_id: "ws", my_role: "owner" };

async function openOntology(t, { ontologyReply, importsReply = (route) => route.fulfill({ json: { imports: [] } }) }) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kb] });
    if (pathname === "/api/v1/kbs/one") return route.fulfill({ json: kb });
    if (pathname === "/api/v1/kbs/one/ontology") return ontologyReply(route);
    if (pathname === "/api/v1/kbs/one/ontology/imports") return importsReply(route);
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/ontology`);
  return page;
}

test("Ontology page shows Ontology unavailable in an alert when the ontology GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openOntology(t, {
    ontologyReply: (route) => route.fulfill({ status: 500, json: { error: "Ontology unavailable" } }),
  });
  await page.getByRole("alert").getByText("Ontology unavailable").waitFor();
});

test("Import panel shows Import history unavailable in an alert and not No imports yet when the imports GET fails with 500", { timeout: 45_000 }, async (t) => {
  const page = await openOntology(t, {
    ontologyReply: (route) => route.fulfill({ json: { entity_types: [], relation_types: [] } }),
    importsReply: (route) => route.fulfill({ status: 500, json: { error: "Import history unavailable" } }),
  });
  await page.getByRole("button", { name: "Import", exact: true }).click();
  await page.getByRole("alert").getByText("Import history unavailable").waitFor();
  assert.equal(await page.getByText("No imports yet.").count(), 0);
});
