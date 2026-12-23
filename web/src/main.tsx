import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "@/App";
import { NavProvider } from "@/lib/nav";
import { ThemeProvider } from "@/lib/theme";
import "./globals.css";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ThemeProvider>
      <NavProvider>
        <App />
      </NavProvider>
    </ThemeProvider>
  </StrictMode>,
);
