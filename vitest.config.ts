import { defineConfig } from "vitest/config";
import vite from "./vite.config.ts";

const { include, ...shared } = vite.test!;
const vstEditor = "src/test/vstEditor.test.tsx";
const vstHost = "src/test/vstHost.test.tsx";

// Only the host suite reads a Node fixture via import.meta.url under jsdom.
export default defineConfig({
  ...vite,
  test: {
    ...shared,
    projects: [
      { extends: true, test: { include, exclude: [vstHost, vstEditor] } },
      // The editor uses the same user-event timer bridge with ordinary jsdom.
      { extends: true, test: { include: [vstEditor], setupFiles: ["./src/test/vstHostSetup.ts"] } },
      {
        extends: true,
        test: {
          include: [vstHost],
          environment: "./src/test/jsdomNode.ts",
          setupFiles: ["./src/test/vstHostSetup.ts"],
        },
      },
    ],
  },
});
