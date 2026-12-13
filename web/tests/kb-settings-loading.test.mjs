import assert from "node:assert/strict";
import test from "node:test";
import { kbRouteEntry, launchPage } from "./support/page-harness.mjs";

const entry = kbRouteEntry({ component: "KbSettings", module: "/src/pages/KbSettings.tsx", path: "settings" });

test("KbSettings shows a loading status with Loading… while the kb detail GET is held", { timeout: 45_000 }, async (t) => {
  const { page, open } = await launchPage(t, entry);
  await page.route("**/api/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/v1/auth/me") return route.fulfill({ json: { id: "user", is_admin: true } });
    if (pathname === "/api/v1/workspaces") return route.fulfill({ json: [{ id: "ws", name: "Workspace" }] });
    if (pathname === "/api/v1/workspaces/ws/kbs") return route.fulfill({ json: [] });
    if (pathname === "/api/v1/kbs/one") {
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      return route.fulfill({ status: 500, json: {} }).catch(() => {});
    }
    return route.fulfill({ json: {} });
  });
  await open(`/kb/one/settings`);
  await page.getByRole("status").getByText("Loading…").waitFor();
});
