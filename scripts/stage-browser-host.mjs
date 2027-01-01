// CI builds for the host architecture. Keep the sidecar out of the desktop
// build configuration used by cargo test and local development.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const triple = /^host: (\S+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))?.[1];
if (!triple || !/^[a-zA-Z0-9_-]+$/.test(triple)) throw new Error("Missing native Rust target");
const suffix = process.platform === "win32" ? ".exe" : "";
const release = resolve(process.env.CARGO_TARGET_DIR || "target", "release");
const stage = resolve("target", "browser-bundle");
mkdirSync(stage, { recursive: true });
const host = join(stage, "flat_browser_host");
copyFileSync(join(release, "flat_browser_host" + suffix), host + "-" + triple + suffix);
writeFileSync(join(stage, "bundle.json"), JSON.stringify({ bundle: { externalBin: [host] } }));
