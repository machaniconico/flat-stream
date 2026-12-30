import { builtinEnvironments } from "vitest/runtime";

// Use jsdom for the UI with Node's module URLs instead of browser asset URLs.
export default { ...builtinEnvironments.jsdom, viteEnvironment: "ssr" };
