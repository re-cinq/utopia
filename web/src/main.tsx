import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { router } from "./router";
import { ToastHost } from "./toast";
import { createQueryClient } from "./queryClient";
import { kbStore } from "./wsStore";
import { initTheme } from "./theme";
import "./styles.css";

// The theme is applied to <html> before rendering: the canvas reads the token for the first time and it must already be correct
initTheme();

const queryClient = createQueryClient(() => kbStore.get() ?? undefined);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
      <ToastHost />
    </QueryClientProvider>
  </StrictMode>,
);
