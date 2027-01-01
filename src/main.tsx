import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles/tokens.css";
import "./styles/glass.css";
import "./styles/global.css";
import "./styles/cards.css";
import "./styles/settings.css";
import "./styles/detail.css";
import "./styles/annotator.css";
import { App } from "./App";
import { DetailWindow } from "./components/DetailWindow";
import { RegionCaptureWindow } from "./components/RegionCaptureWindow";

const params = new URLSearchParams(window.location.search);
const windowMode = params.get("window");
const detailItemId = params.get("itemId") ?? "";
const regionSessionId = params.get("sessionId") ?? "";

const rootElement = document.getElementById("root");
if (rootElement) {
  createRoot(rootElement).render(
    <StrictMode>
      {windowMode === "region" ? (
        <RegionCaptureWindow sessionId={regionSessionId} />
      ) : windowMode === "detail" ? (
        <DetailWindow initialItemId={detailItemId} />
      ) : (
        <App />
      )}
    </StrictMode>
  );
}
