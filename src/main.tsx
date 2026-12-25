import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { TrayPopover } from "./components/TrayPopover";
import "./styles/app.css";

const isTrayPopover =
  new URLSearchParams(window.location.search).get("view") === "tray";

if (isTrayPopover) {
  document.documentElement.classList.add("tray-mode");
  if (!navigator.platform.toLowerCase().includes("mac")) {
    document.documentElement.classList.add("tray-soft-shadow");
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {isTrayPopover ? <TrayPopover /> : <App />}
  </React.StrictMode>,
);
