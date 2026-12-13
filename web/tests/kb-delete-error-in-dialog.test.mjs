import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "KbSettings", module: "/src/pages/KbSettings.tsx", path: "settings", searchKeys: ["src"] });

const kbRecord = { id: "one", name: "one", workspace_id: "ws", my_role: "owner", visibility: "open", description: "", is_default: false };

async function openPage(t, url, handle) {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [kbRecord] });
    if (pathname === "/api/v1/kbs/one" && route.request().method() === "GET") return route.fulfill({ json: kbRecord });
    if (pathname === "/api/v1/kbs/one/readiness") return route.fulfill({ json: {} });
    const reply = await handle(route, pathname);
    return route.fulfill(reply ?? { json: {} }).catch(() => {});
  });
  await open(`${url}`);
  return page;
}

test("Delete dialog shows The base still has running jobs inside the dialog when the kb DELETE fails with 409", { timeout: 45_000 }, async (t) => {
  const page = await openPage(t, "/kb/one/settings", async (route, pathname) => {
    if (pathname === "/api/v1/kbs/one" && route.request().method() === "DELETE") {
      return { status: 409, json: { error: "The base still has running jobs" } };
    }
  });
  await page.getByText("Danger zone").click();
  await page.getByRole("button", { name: "Delete", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("textbox").fill("one");
  await Promise.all([
    page.waitForResponse((response) => response.request().method() === "DELETE"),
    dialog.getByRole("button", { name: "Delete permanently" }).click(),
  ]);
  await dialog.getByText("The base still has running jobs").waitFor();
});
