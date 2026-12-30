import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource-variable/noto-sans-jp";
import "./index.css";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { runningInTauri } from "./lib/studioApi";
import { useStudio } from "./store/studio";

const root = createRoot(document.getElementById("root")!);
void import("./App").then(({ default: App }) => {
  root.render(<StrictMode><App /></StrictMode>);
});

if (runningInTauri()) {
  const refresh = () => {
    const { api } = useStudio.getState();
    void api.getSystemCapabilities().then(capabilities => {
      if (useStudio.getState().api === api) useStudio.setState({ capabilities });
    }).catch(() => {});
  };
  window.addEventListener("whip-availability", refresh);
  void import("./lib/whipMedia").then(async ({ installWhipMediaBridge }) => {
    const dispose = await installWhipMediaBridge();
    window.addEventListener("pagehide", dispose, { once: true });
  }).catch(() => {
    useStudio.setState(({ capabilities }) => ({
      capabilities: capabilities && { ...capabilities, whipAvailable: false },
    }));
  });
}
