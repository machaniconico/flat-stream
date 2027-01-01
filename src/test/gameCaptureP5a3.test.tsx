import { spawnSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { createHash } from "node:crypto";
import {
  appendFileSync, cpSync, lstatSync, linkSync, mkdirSync, mkdtempSync, readFileSync,
  rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { LayerPanel } from "../components/LayerPanel";
import { createBrowserApi } from "../lib/browserEngine";
import type { StudioApi } from "../lib/studioApi";
import type { GameCaptureCapability, GameCaptureStatus, VideoCaptureTarget } from "../lib/types";
import { resetStudio, useStudio } from "../store/studio";

const repo = process.cwd();
const verifier = resolve(repo, "scripts/verify-ev-signing.mjs");
const manifestPath = resolve(repo, "scripts/windows-signing-targets.json");
const secrets = ["SM_API_KEY", "SM_CLIENT_CERT_FILE_B64", "SM_CLIENT_CERT_PASSWORD"] as const;
const vars = ["SM_HOST", "SM_KEYPAIR_ALIAS", "FLAT_EV_SIGNER_SHA256", "FLAT_EV_SIGNING_ENFORCED"];
const codes = [
  "EV_SIGN_SKIPPED", "EV_SIGN_VERIFIED", "EV_SIGN_CONTEXT_DENIED", "EV_SIGN_CONFIG_INVALID",
  "EV_SIGN_TARGET_INVALID", "EV_SIGN_FAILED", "EV_SIGN_VERIFY_FAILED", "EV_SIGN_CLEANUP_FAILED",
] as const;
const targets = [
  { id: "app", path: "payload/flat-studio.exe" },
  { id: "capture-helper", path: "review/flat_game_capture_helper.exe" },
  { id: "capture-hook", path: "review/VkLayerFlatStreamCapture.dll" },
  { id: "msi", path: "installers/flat-stream-x64.msi" },
  { id: "nsis", path: "installers/flat-stream-x64-setup.exe" },
];
const manifest = { schemaVersion: 1, targets };
const signerPin = "aB012345".repeat(8);
const configError = "EV_SIGN_CONFIG_INVALID";
const targetError = "EV_SIGN_TARGET_INVALID";
const verifyError = "EV_SIGN_VERIFY_FAILED";

type Evidence = typeof goodEvidence;
type Metadata = { type: string; nlink: number; size: number; reparse: boolean };
type Plan = {
  root: string;
  manifest: unknown;
  expectedSignerSha256: string;
  inspect: (path: string, id: string) => unknown;
  probe?: (path: string) => Metadata;
};
type Signing = {
  decideSigningMode(input: unknown): "unsigned" | "required";
  verifySigningPlan(input: Plan): Promise<"verified">;
};
const goodEvidence = {
  exitCode: 0, formatOk: true, embedded: true, primaryCount: 1,
  signerSha256: signerPin.toLowerCase(), codeSigningEku: true, evPolicy: true,
  fileDigestSha256: true, trustedRfc3161Sha256: true,
};

async function signing(): Promise<Signing> {
  const entry = "../../scripts/verify-ev-signing.mjs";
  return import(/* @vite-ignore */ entry) as Promise<Signing>;
}

const temporary = new Set<string>();
function temp() {
  const path = mkdtempSync(join(tmpdir(), "p5a3-"));
  temporary.add(path);
  return path;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  for (const path of temporary) rmSync(path, { recursive: true, force: true });
  temporary.clear();
});

function staging() {
  const root = join(temp(), "stage");
  for (const [index, target] of targets.entries()) {
    const path = join(root, target.path);
    mkdirSync(dirname(path), { recursive: true });
    // The inspect port supplies format evidence. Each staged file has distinct bytes.
    writeFileSync(path, Buffer.from([11, 73, index]));
  }
  return root;
}

function checkError(error: unknown, code: string) {
  expect(error).toBeInstanceOf(Error);
  expect(error).toHaveProperty("message", code);
  expect(error).toHaveProperty("code", code);
  expect(error).not.toHaveProperty("cause");
}

function thrown(run: () => unknown, code: string) {
  let error: unknown;
  try { run(); } catch (caught) { error = caught; }
  checkError(error, code);
}

async function rejected(promise: Promise<unknown>, code: string) {
  expect(promise).toBeInstanceOf(Promise);
  await promise.then(
    () => { throw new Error("The verifier accepted an invalid signing plan"); },
    (error: unknown) => checkError(error, code),
  );
}

type Block = { key: string; indent: number; body: string; value: string };

// Read only the mapping and sequence boundaries used by the workflow contract.
function blocks(source: string, indent: number, sequence = false): Block[] {
  const lines = source.split(/\r?\n/);
  const entries: { key: string; value: string; index: number }[] = [];
  for (const [index, line] of lines.entries()) {
    if (line.match(/^ */)?.[0].length !== indent) continue;
    const pattern = sequence ? /^-\s+([\w-]+):\s*(.*)$/ : /^['"]?([\w-]+)['"]?:\s*(.*)$/;
    const match = line.trimStart().match(pattern);
    if (match) entries.push({ key: match[1]!, value: match[2]!, index });
  }
  return entries.map(({ key, value, index }, i) => ({
    key, value, indent, body: lines.slice(index, entries[i + 1]?.index ?? lines.length).join("\n"),
  }));
}

function field(parent: Block, key: string) {
  const match = blocks(parent.body, parent.indent + 2).find(item => item.key === key);
  expect(match, `${parent.key}.${key}`).toBeDefined();
  return match!;
}

const workflowPath = resolve(repo, ".github/workflows/build.yml");
function workflow() {
  const source = readFileSync(workflowPath, "utf8");
  const root = blocks(source, 0);
  const on = root.find(block => block.key === "on")!;
  const jobs = root.find(block => block.key === "jobs")!;
  const windows = field(jobs, "build-windows");
  const list = field(windows, "steps");
  const steps = blocks(list.body, list.indent + 2, true);
  return { source, on, jobs, windows, steps };
}

function stepField(step: Block, key: string) {
  if (step.key === key) return step.value;
  const fields = blocks(step.body, step.indent + 2);
  const found = fields.find(block => block.key === key);
  return found?.value.match(/^[>|][+-]?$/) ? found.body : found?.value ?? "";
}

function checkedStep(steps: Block[], predicate: (step: Block) => boolean, label: string, after = -1) {
  const index = steps.findIndex((step, i) => i > after && predicate(step));
  expect(index, label).toBeGreaterThan(after);
  return index;
}

const command = (step: Block) => stepField(step, "run");
const condition = (step: Block) => stepField(step, "if");
const uses = (step: Block) => stepField(step, "uses");
const artifact = (step: Block, name: string) =>
  /actions\/upload-artifact@/.test(uses(step)) && new RegExp(`^\\s+name:\\s*['"]?${name}['"]?\\s*$`, "m").test(step.body);

function referencedScripts(source: string) {
  const paths = new Set(source.match(/\bscripts[\\/][\w.-]+\.(?:mjs|cjs|js|ps1|sh)\b/g) ?? []);
  return [...paths].map(path => readFileSync(resolve(repo, path.replaceAll("\\", "/")), "utf8")).join("\n");
}

it("p5a3_workflow_confines_ev_secrets_to_allowed_windows_steps", () => {
  const { source, on, jobs, windows, steps } = workflow();
  const dispatch = field(field(field(on, "workflow_dispatch"), "inputs"), "require_ev_signing");
  expect(field(dispatch, "type").value).toBe("boolean");
  expect(field(dispatch, "default").value).toBe("false");
  expect(field(on, "pull_request").body).toMatch(/branches:[\s\S]*\bmain\b/);
  expect(field(on, "push").body).toMatch(/branches:[\s\S]*\bmain\b/);
  expect(field(on, "push").body).toMatch(/tags:[\s\S]*v\*/);
  expect(source).not.toMatch(/^\s*pull_request_target\s*:/m);

  const environment = field(windows, "environment").body;
  expect(environment).toContain("windows-ev-signing");
  expect(environment).toContain("windows-unsigned");
  for (const token of ["machaniconico/flat-stream", "refs/heads/main", "refs/tags/v",
    "github.event_name", "push", "workflow_dispatch"]) {
    expect(environment, token).toContain(token);
  }
  expect(environment).toMatch(/&&\s*['"]windows-ev-signing['"]\s*\|\|\s*['"]windows-unsigned['"]/);
  expect(environment).not.toMatch(/(?:==|contains\()\s*['"]pull_request['"]/);
  expect(field(windows, "permissions").body).toMatch(/contents:\s*read\b/);

  const checkout = steps.find(step => /actions\/checkout@/.test(uses(step)))!;
  expect(checkout.body).toMatch(/persist-credentials:\s*false/);
  expect(checkout.body).toMatch(/\bref:[^\n]*(?:github\.sha|event\.[\w.]+sha|[\w.]+outputs\.[\w-]*sha)/);
  const admission = checkedStep(steps, step => /decideSigningMode/.test(command(step) + referencedScripts(command(step))), "mode decision");
  const provenance = checkedStep(steps, step => /merge-base\s+--is-ancestor/.test(command(step) + referencedScripts(command(step))), "tag ancestry");
  expect(provenance).toBeLessThan(admission);
  const boundary = command(steps[provenance]!);
  const trusted = boundary + referencedScripts(boundary);
  expect(trusted).toMatch(/refs\/(?:remotes\/\w+\/|heads\/)main|\b(?:origin|upstream)\/main\b/);
  expect(trusted).toMatch(/git\s+rev-parse[^\n]*(?:HEAD|\^\{commit\})/);
  expect(trusted).toMatch(/(?:github\.sha|GITHUB_SHA|event\.[\w.]+sha|EXPECTED_SHA)/i);
  expect(trusted).toMatch(/(?:throw\b|exit\s+1\b|\|\|)/);
  const gate = steps[admission]!;
  const gateCode = command(gate) + referencedScripts(command(gate));
  expect(gate.body).toMatch(/vars\.FLAT_EV_SIGNING_ENFORCED\b/);
  expect(gateCode).toMatch(/FLAT_EV_SIGNING_ENFORCED/);
  expect(gateCode).toMatch(/(?:===|!==|-c(?:eq|ne))\s*['"]true['"]/);
  expect(gateCode).toMatch(/(?:===|!==|-c?(?:eq|ne))\s*['"]{2}|\bisNullOrEmpty\b/i);
  expect(gateCode).toMatch(/EV_SIGN_CONFIG_INVALID/);
  expect(gateCode).toMatch(/requireEvSigning\s*[:=][\s\S]{0,350}(?:\|\||-or)|(?:\|\||-or)[^\n]*\n[^\n]*requireEvSigning/i);
  expect(gate.body).toMatch(/inputs\.require_ev_signing\b/);
  expect(gateCode).toMatch(/eligible/);
  expect(gateCode).toMatch(/trim\(\)|IsNullOrWhiteSpace/i);
  expect(windows.body).toMatch(/outputs:[\s\S]*?mode:\s*\$\{\{\s*steps\.[\w-]+\.outputs\.mode\s*\}\}/);

  for (const secret of secrets) {
    const expression = new RegExp(`\\$\\{\\{\\s*secrets(?:\\.${secret}|\\[['"]${secret}['"]\\])\\s*\\}\\}`, "g");
    const occurrences = source.match(expression) ?? [];
    expect(occurrences.length, secret).toBeGreaterThan(0);
    let allowed = 0;
    for (const [index, step] of steps.entries()) {
      const env = blocks(step.body, step.indent + 2).find(block => block.key === "env");
      const used = env ? [...env.body.matchAll(expression)].length : 0;
      if (!used) continue;
      allowed += used;
      if (index !== admission) {
        expect(condition(step)).toMatch(/\bmode\b[^\n]*\brequired\b/);
        const script = command(step) + referencedScripts(command(step));
        expect(script).toMatch(/signtool[\s\S]*\bsign\b/i);
        expect(command(step)).not.toMatch(/\b(?:cargo build|pnpm tauri|npm install|cargo test)\b/i);
      }
    }
    expect(allowed, `${secret} expression outside an allowed step env`).toBe(occurrences.length);
  }
  expect(jobs.body).not.toMatch(/(?:if|run):[^\n]*\$\{\{\s*secrets\./);
  expect(windows.body).not.toMatch(/\b(?:set\s+-[^\s]*x|Set-PSDebug)\b/i);
  const configuration = gateCode + referencedScripts(windows.body);
  for (const token of ["SM_HOST", "https", "SM_KEYPAIR_ALIAS", "FLAT_EV_SIGNER_SHA256", "EV_SIGN_CONFIG_INVALID"]) {
    expect(configuration).toContain(token);
  }
  for (const token of [/userinfo|username/i, /query|search/i, /fragment|\.hash/i, /127|128/]) {
    expect(configuration).toMatch(token);
  }
});

it("p5a3_workflow_orders_sign_bundle_verify_and_release_uploads", () => {
  const { source, jobs, windows, steps } = workflow();
  const required = (step: Block) => /mode[^\n]*['"]required['"]/.test(condition(step));
  const unsigned = (step: Block) => /mode[^\n]*['"]unsigned['"]/.test(condition(step));
  const expanded = (step: Block) => command(step) + "\n" + referencedScripts(command(step));
  const app = checkedStep(steps, step => required(step) && /pnpm\s+tauri\s+build[^\n]*--no-bundle/.test(command(step)), "unbundled application build");
  const payload = checkedStep(steps, step => required(step) &&
    /(?:payload|flat-studio\.exe)/i.test(command(step)) && /signtool[\s\S]*\bsign\b/i.test(expanded(step)), "sign app, helper and DLL", app);
  const bundle = checkedStep(steps, step => required(step) &&
    /pnpm\s+tauri\s+bundle[^\n]*--bundles\s+msi,nsis/.test(command(step)), "bundle signed app", payload);
  expect(command(steps[bundle]!)).toContain("--no-binary-patching");
  expect(command(steps[bundle]!)).toContain("--no-sign");
  const installers = checkedStep(steps, step => required(step) &&
    /(?:installer|msi|nsis)/i.test(command(step)) && /signtool[\s\S]*\bsign\b/i.test(expanded(step)), "sign MSI and NSIS", bundle);
  const verified = checkedStep(steps, step => required(step) && /verify-ev-signing\.mjs/.test(command(step)), "verify all five staged targets", installers);
  expect(command(steps[verified]!)).toContain("--expected-signer-sha256");
  expect(command(steps[verified]!)).toContain("--root");
  const preVerify = steps.slice(payload, bundle + 1).map(expanded).join("\n");
  const postVerify = steps.slice(bundle, verified + 1).map(expanded).join("\n");
  for (const role of ["flat-studio.exe", "flat_game_capture_helper.exe", "VkLayerFlatStreamCapture.dll"]) {
    expect(preVerify).toContain(role);
  }
  for (const phase of [preVerify, postVerify]) {
    expect(phase).toMatch(/(?:Get-FileHash|sha256|SHA256)/i);
  }
  expect(postVerify).toMatch(/(?:payload|flat-studio\.exe)[\s\S]*(?:hash|sha256)|(?:hash|sha256)[\s\S]*(?:payload|flat-studio\.exe)/i);
  const ordinary = checkedStep(steps, step => unsigned(step) &&
    /pnpm\s+tauri\s+build[^\n]*--bundles\s+msi,nsis/.test(command(step)), "unsigned MSI and NSIS build");
  const orders = ["windows-msi", "windows-nsis", "windows-ev-review"].map(name => ({
    name, locations: steps.flatMap((step, index) => artifact(step, name) ? [index] : []),
  }));
  for (const { name, locations } of orders) {
    expect(locations.length, name).toBeGreaterThan(0);
    for (const index of locations) {
      const upload = steps[index]!;
      expect(condition(upload)).not.toMatch(/always\(|failure\(|cancelled\(/);
      expect(upload.body).not.toMatch(/path:\s*(?:[|>]\s*\n\s*)?(?:\$\{\{\s*(?:runner\.temp|github\.workspace)\s*\}\}|\$\{?RUNNER_TEMP\}?)(?:\s*$|\/\*)/im);
      if (!unsigned(upload)) expect(index).toBeGreaterThan(verified);
      if (!required(upload)) expect(index).toBeGreaterThan(ordinary);
      if (name === "windows-ev-review") {
        expect(required(upload)).toBe(true);
        expect(upload.body).toMatch(/\b[\w.-]+\.zip\b/);
      }
    }
  }
  for (const index of [payload, installers, verified]) {
    const step = steps[index]!;
    expect(stepField(step, "timeout-minutes")).toMatch(/^[1-9]\d*$/);
    expect(stepField(step, "continue-on-error")).toMatch(/^(?:false)?$/);
  }
  const requiredCode = steps.filter(step => !unsigned(step)).map(expanded).join("\n");
  const fixedTsa = "https://timestamp.digicert.com";
  expect(requiredCode).toContain(fixedTsa);
  expect(requiredCode).toMatch(/\/fd\s+['"]?SHA256/i);
  expect(requiredCode).toMatch(/\/td\s+['"]?SHA256/i);
  expect(requiredCode).toMatch(/['"]?\/tr['"]?/i);
  expect(requiredCode).not.toMatch(/\/t\s+https?:\/\/|https?:\/\/timestamp\.(?!digicert\.com)/i);
  const signingCode = expanded(steps[payload]!) + expanded(steps[installers]!);
  if (/\b(?:retry|attempts?)\b/i.test(signingCode)) {
    expect(signingCode).toMatch(/(?:retry|retries)[^\r\n]*(?:<=\s*2|<\s*3|-le\s+2|[:=]\s*2\b)|attempt[^\r\n]*(?:<=\s*[23]|<\s*[34]|-le\s+[23]|[:=]\s*[23]\b)|\b1\.\.[23]\b/i);
  }

  for (const step of steps.filter(step => !unsigned(step))) {
    const action = uses(step);
    if (action && !action.startsWith("./")) expect(action).toMatch(/@[0-9a-f]{40}$/i);
    if (/actions\/cache(?:\/restore)?@|swatinem\/rust-cache@/i.test(action)) {
      expect(step.body).not.toMatch(/CARGO_TARGET_DIR|(?:^|[\/ ])target(?:[\/\s]|$)/m);
      expect(action).not.toMatch(/swatinem\/rust-cache@/i);
    }
  }
  expect(windows.body).toMatch(/CARGO_TARGET_DIR:/);
  const release = blocks(jobs.body, jobs.indent + 2).find(job => /release|publish/.test(job.key))!;
  expect(release).toBeDefined();
  expect(field(release, "needs").body).toContain("build-windows");
  expect(field(release, "permissions").body).toMatch(/contents:\s*write\b/);
  expect(release.body).not.toMatch(/always\(|windows-ev-review/);
  expect(release.body).toMatch(/windows-msi/);
  expect(release.body).toMatch(/windows-nsis/);
  const publication = release.body + referencedScripts(release.body);
  expect(publication).toMatch(/needs\.build-windows\.outputs\.mode/);
  expect(publication).toMatch(/\bunsigned\b[\s\S]*(?:asset|release)/i);
  expect(publication).toMatch(/(?:view|list|GET)[^\n]*(?:asset|release)|(?:asset|release)[^\n]*(?:view|list|GET)/i);
  if (publication.includes("--clobber")) {
    expect(publication).toMatch(/\brequired\b[\s\S]*--clobber|--clobber[\s\S]*\brequired\b/);
  }
  expect(publication).not.toMatch(/\bunsigned\b[^\n]*--clobber/);
  const concurrency = (blocks(release.body, release.indent + 2).find(block => block.key === "concurrency")
    ?? blocks(source, 0).find(block => block.key === "concurrency"))!;
  expect(concurrency).toBeDefined();
  expect(field(concurrency, "group").value).toMatch(/github\.ref\b/);
  expect(field(concurrency, "cancel-in-progress").value).toBe("false");
});

it("p5a3_signing_mode_is_fail_closed_for_required_and_partial_configuration", async () => {
  const { decideSigningMode } = await signing();
  const good = { eligible: true, requireEvSigning: false, credentialsPresent: [true, true, true], configValid: true };
  for (const eligible of [false, true]) {
    for (const requireEvSigning of [false, true]) {
      for (const configValid of [false, true]) {
        for (let mask = 0; mask < 8; mask += 1) {
          const credentialsPresent = [1, 2, 4].map(bit => (bit & mask) !== 0);
          const input = { eligible, requireEvSigning, credentialsPresent, configValid };
          if (!eligible) {
            if (requireEvSigning || mask !== 0) thrown(() => decideSigningMode(input), "EV_SIGN_CONTEXT_DENIED");
            else expect(decideSigningMode(input)).toBe("unsigned");
          } else if (mask === 0 && !requireEvSigning) {
            expect(decideSigningMode(input)).toBe("unsigned");
          } else if (mask === 7 && configValid) {
            expect(decideSigningMode(input)).toBe("required");
          } else {
            thrown(() => decideSigningMode(input), configError);
          }
        }
      }
    }
  }
  for (const key of Object.keys(good) as (keyof typeof good)[]) {
    const missing: Partial<typeof good> = { ...good };
    delete missing[key];
    thrown(() => decideSigningMode(missing), configError);
    for (const invalid of [null, undefined, 1, "true", {}]) {
      thrown(() => decideSigningMode({ ...good, [key]: invalid }), configError);
    }
  }
  for (const credentialsPresent of [[], [true], [true, true], [true, true, true, true], [true, true, 1],
    [true, , true], [false, "false", false]]) {
    thrown(() => decideSigningMode({ ...good, credentialsPresent }), configError);
  }
  for (const input of [null, [], { ...good, fork: false }]) {
    thrown(() => decideSigningMode(input), configError);
  }

  const imported = runNode(["--input-type=module", "-e", 'await import(process.argv[1]);', pathUrl(verifier)]);
  expect(imported.status).toBe(0);
  expect(imported.stdout).toBe("");
  expect(imported.stderr).toBe("");
});

function pathUrl(path: string) {
  // Node CLI module specifiers on Windows require a file URL.
  return pathToFileURL(path).href;
}

function runNode(args: string[], extraEnv: Record<string, string> = {}, cwd = repo) {
  const result = spawnSync(process.execPath, args, {
    cwd, encoding: "utf8", timeout: 8_000,
    env: { ...process.env, ...Object.fromEntries(secrets.map(name => [name, ""])), ...extraEnv },
  });
  expect(result.error).toBeUndefined();
  return result;
}

function cli(args: string[], platform: "win32" | "linux", debug = "0") {
  let setup = `Object.defineProperty(process, 'platform', { value: ${JSON.stringify(platform)} });`;
  if (platform === "linux") {
    setup += `
      import fs from "node:fs";
      import { syncBuiltinESMExports } from "node:module";
      const root = process.argv[process.argv.indexOf("--root") + 1];
      for (const [module, methods] of [
        [fs, ["readFile", "readFileSync", "readdir", "readdirSync", "lstat", "lstatSync",
          "stat", "statSync", "existsSync", "realpathSync", "openSync"]],
        [fs.promises, ["readFile", "readdir", "lstat", "stat", "realpath", "open"]],
      ]) {
        for (const method of methods) {
          const original = module[method];
          module[method] = function(path, ...args) {
            const name = String(path);
            if (name.endsWith("windows-signing-targets.json") || name.includes(root)) {
              process.stderr.write("test detected staging access on an unsupported platform\\n");
            }
            return original.call(this, path, ...args);
          };
          if (original.native) module[method].native = original.native;
        }
      }
      syncBuiltinESMExports();
    `;
  }
  const preload = `data:text/javascript,${encodeURIComponent(setup)}`;
  return runNode(["--import", preload, verifier, ...args], { RUNNER_DEBUG: debug });
}

function expectCli(result: ReturnType<typeof runNode>, code: string) {
  expect(result.stderr).toBe("");
  expect(result.stdout).toMatch(new RegExp(`^${code}(?: (?:${targets.map(role => role.id).join("|")}))?\\n$`));
  expect(result.status === 0).toBe(code === "EV_SIGN_VERIFIED" || code === "EV_SIGN_SKIPPED");
}

it("p5a3_signing_manifest_requires_all_roles_and_rejects_unsafe_files", async () => {
  const raw = readFileSync(manifestPath, "utf8");
  expect(JSON.parse(raw)).toEqual(manifest);
  const { verifySigningPlan } = await signing();
  async function invalid(root: string, input: unknown, probe?: Plan["probe"]) {
    const inspect = vi.fn(() => goodEvidence);
    await rejected(verifySigningPlan({ root, manifest: input, expectedSignerSha256: signerPin, inspect, probe }), targetError);
    expect(inspect).not.toHaveBeenCalled();
  }

  const root = staging();
  const manifestWithPath = (path: string) => ({
    ...manifest, targets: [{ ...targets[0]!, path }, ...targets.slice(1)],
  });
  for (const path of [
    resolve(root, targets[0]!.path), "/payload/flat-studio.exe", "//server/share/flat-studio.exe",
    "C:/payload/flat-studio.exe", "C:payload/flat-studio.exe", "\\\\server\\share\\flat-studio.exe",
    "../payload/flat-studio.exe", "payload/../payload/flat-studio.exe", "payload/./flat-studio.exe",
    "payload//flat-studio.exe", "payload/flat-studio.exe:stream", "payload/flat-studio.dll",
    "Payload/FLAT-STUDIO.EXE", "PAYLOAD/flat-studio.exe/",
  ]) await invalid(root, manifestWithPath(path));
  for (const input of [
    null, [], { ...manifest, schemaVersion: 2 }, { ...manifest, schemaVersion: "1" },
    { ...manifest, extra: true }, { targets }, { schemaVersion: 1 },
    { ...manifest, targets: targets.slice(1) }, { ...manifest, targets: [...targets, targets[0]] },
    { ...manifest, targets: [targets[1], targets[0], ...targets.slice(2)] },
    { ...manifest, targets: [{ ...targets[0]!, extra: true }, ...targets.slice(1)] },
    { ...manifest, targets: [{ ...targets[0]!, id: targets[1]!.id }, ...targets.slice(1)] },
    { ...manifest, targets: [{ ...targets[0]!, path: targets[1]!.path.toUpperCase() }, ...targets.slice(1)] },
    { ...manifest, targets: [{ id: targets[0]!.id }, ...targets.slice(1)] },
  ]) await invalid(root, input);
  await invalid(".", manifest);

  for (const mutate of [
    (dir: string) => rmSync(join(dir, targets[4]!.path)),
    (dir: string) => writeFileSync(join(dir, "review/extra.exe"), "extra"),
    (dir: string) => mkdirSync(join(dir, "empty")),
    (dir: string) => mkdirSync(join(dir, "payload/empty")),
    (dir: string) => writeFileSync(join(dir, targets[2]!.path), ""),
    (dir: string) => {
      const path = join(dir, targets[2]!.path);
      rmSync(path);
      mkdirSync(path);
    },
    (dir: string) => writeFileSync(join(dir, targets[2]!.path), readFileSync(join(dir, targets[1]!.path))),
    (dir: string) => linkSync(join(dir, targets[0]!.path), join(dirname(dir), "hardlink.exe")),
    (dir: string) => {
      const outside = join(dirname(dir), "outside-review");
      mkdirSync(outside);
      for (const target of targets.slice(1, 3)) {
        writeFileSync(join(outside, target.path.split("/")[1]!), readFileSync(join(dir, target.path)));
      }
      rmSync(join(dir, "review"), { recursive: true });
      symlinkSync(outside, join(dir, "review"), "junction");
    },
  ]) {
    const dir = staging();
    mutate(dir);
    await invalid(dir, manifest);
  }

  for (const override of [{ reparse: true }, { type: "symlink" }, { type: "directory" }, { nlink: 2 }, { size: 0 }]) {
    const probe = vi.fn((path: string): Metadata => {
      const info = lstatSync(path);
      const metadata = { type: info.isDirectory() ? "directory" : "file", nlink: info.nlink, size: info.size, reparse: false };
      return path === join(root, targets[0]!.path) ? { ...metadata, ...override } : metadata;
    });
    await invalid(root, manifest, probe);
    expect(probe).toHaveBeenCalledWith(join(root, targets[0]!.path));
  }
  const parentProbe = vi.fn((path: string): Metadata => {
    const info = lstatSync(path);
    return {
      type: info.isDirectory() ? "directory" : "file", nlink: info.nlink, size: info.size,
      reparse: path === join(root, "review"),
    };
  });
  await invalid(root, manifest, parentProbe);
  expect(parentProbe).toHaveBeenCalledWith(join(root, "review"));

  // Read the repository manifest through the real CLI from an isolated copy.
  // Duplicate JSON keys deliberately repeat the same value.
  const sandbox = temp();
  cpSync(resolve(repo, "scripts"), join(sandbox, "scripts"), { recursive: true });
  const duplicateManifests = [
    raw.replace(/"schemaVersion"\s*:\s*1/, '"schemaVersion":1,"schemaVersion":1'),
    raw.replace(/"id"\s*:\s*"app"/, '"id":"app","id":"app"'),
    raw.replace(/"path"\s*:\s*"payload\/flat-studio\.exe"/,
      '"path":"payload/flat-studio.exe","path":"payload/flat-studio.exe"'),
  ];
  for (const duplicate of duplicateManifests) {
    expect(duplicate).not.toBe(raw);
    expect(JSON.parse(duplicate)).toEqual(manifest);
    writeFileSync(join(sandbox, "scripts", "windows-signing-targets.json"), duplicate);
    const preload = "data:text/javascript,Object.defineProperty(process,'platform',{value:'win32'})";
    expectCli(runNode(["--import", preload, join(sandbox, "scripts", "verify-ev-signing.mjs"),
      "--root", root, "--expected-signer-sha256", signerPin], {}, sandbox), targetError);
  }
});

it("p5a3_verifier_requires_embedded_ev_signatures_rfc3161_and_unchanged_bytes", async () => {
  const { verifySigningPlan } = await signing();
  const root = staging();
  const inspect = vi.fn(async () => goodEvidence);
  const plan: Plan = { root, manifest, expectedSignerSha256: signerPin, inspect };
  const pending = verifySigningPlan(plan);
  expect(pending).toBeInstanceOf(Promise);
  await expect(pending).resolves.toBe("verified");
  expect(inspect.mock.calls).toEqual(targets.map(role => [join(root, role.path), role.id]));

  const invalidFields: [keyof Evidence, unknown][] = [
    ["exitCode", 1], ["exitCode", 2], ["exitCode", "0"], ["exitCode", 0.5],
    ["primaryCount", 0], ["primaryCount", 2], ["primaryCount", "1"], ["primaryCount", 1.5],
    ["signerSha256", "b".repeat(64)], ["signerSha256", signerPin.slice(1)],
    ["signerSha256", "g".repeat(64)], ["signerSha256", ` ${signerPin}`],
  ];
  for (const [key, value] of Object.entries(goodEvidence)) {
    if (typeof value === "boolean") {
      for (const bad of [false, 1, "true", null]) invalidFields.push([key as keyof Evidence, bad]);
    }
  }
  for (const target of targets) {
    async function invalidate(mutate: () => unknown) {
      const adapter = vi.fn((_path: string, id: string) => id === target.id ? mutate() : goodEvidence);
      await rejected(verifySigningPlan({ ...plan, inspect: adapter }), verifyError);
      expect(adapter).toHaveBeenCalledWith(join(root, target.path), target.id);
    }
    for (const [key, value] of invalidFields) await invalidate(() => ({ ...goodEvidence, [key]: value }));
    for (const key of Object.keys(goodEvidence) as (keyof Evidence)[]) {
      const incomplete: Partial<Evidence> = { ...goodEvidence };
      delete incomplete[key];
      await invalidate(() => incomplete);
    }
    for (const invalid of [null, [], { ...goodEvidence, timestamp: "legacy countersignature" }]) {
      await invalidate(() => invalid);
    }
    await invalidate(() => { throw new Error("synthetic spawn failure"); });
    await invalidate(() => Promise.reject(Object.assign(new Error("synthetic timeout"), { code: "ETIMEDOUT" })));

    const next = targets[targets.indexOf(target) + 1];
    for (const mutateAt of [target.id, next?.id].filter(Boolean)) {
      const fresh = staging();
      const modified = join(fresh, target.path);
      const firstHash = createHash("sha256").update(readFileSync(modified)).digest("hex");
      await rejected(verifySigningPlan({
        ...plan, root: fresh,
        inspect: async (_path, id) => {
          if (id === mutateAt) appendFileSync(modified, "changed");
          return goodEvidence;
        },
      }), verifyError);
      expect(createHash("sha256").update(readFileSync(modified)).digest("hex")).not.toBe(firstHash);
    }
  }

  const args = ["--root", root, "--expected-signer-sha256", signerPin];
  for (const argv of [
    [], ["--root", root], ["--expected-signer-sha256", signerPin],
    [...args, "--unknown"], [...args, "--root", root], [...args, "--expected-signer-sha256", signerPin],
    ...[signerPin.slice(1), "z".repeat(64), ` ${signerPin}`, `${signerPin} `,
      `0x${signerPin}`, signerPin.match(/../g)!.join(":")].map(pin => ["--root", root, "--expected-signer-sha256", pin]),
  ]) expectCli(cli(argv, "win32"), configError);
  const missing = join(temp(), "never-created");
  expectCli(cli(["--root", missing, "--expected-signer-sha256", signerPin], "linux", "1"), verifyError);
});

const credential = 'Synth-P5A3+"\\/秘密? pass%'.repeat(5);
const p12Path = String.raw`C:\Users\P5A3Private\credentials\client.p12`;
function secretForms(value: string) {
  const bytes = Buffer.from(value, "utf8");
  const base64 = bytes.toString("base64");
  return [
    value, base64, bytes.toString("base64url"), bytes.toString("hex"),
    encodeURIComponent(value), JSON.stringify(value).slice(1, -1),
    Buffer.from(value, "utf16le").toString("base64"),
    Buffer.from(value, "utf16le").toString("hex"),
    Buffer.from(value, "utf16le").toString("latin1"),
    ...[64, 76].flatMap(width => {
      const chunks = base64.match(new RegExp(`.{1,${width}}`, "g"))!;
      return [chunks.join("\n"), chunks.join("\r\n")];
    }),
  ];
}

it("p5a3_signing_never_emits_credential_or_tool_payloads", async () => {
  const { verifySigningPlan } = await signing();
  const variants = [...secretForms(credential), ...secretForms(p12Path)];
  const toolPayload = [...variants, `signtool /password "${credential}" "${p12Path}"`].join("\n");
  const stdout = vi.spyOn(process.stdout, "write");
  const stderr = vi.spyOn(process.stderr, "write");
  const log = vi.spyOn(console, "log");
  const warn = vi.spyOn(console, "warn");
  const error = vi.spyOn(console, "error");
  const output = vi.spyOn(console, "info");
  const root = staging();
  const [githubEnv, githubOutput, summary] = ["env", "output", "summary"].map(name => join(dirname(root), name));
  for (const file of [githubEnv!, githubOutput!, summary!]) writeFileSync(file, "");
  const env = { GITHUB_ENV: githubEnv!, GITHUB_OUTPUT: githubOutput!, GITHUB_STEP_SUMMARY: summary!,
    ...Object.fromEntries(secrets.map(name => [name, credential])), RUNNER_DEBUG: "1" };
  try {
    for (const [name, value] of Object.entries(env)) vi.stubEnv(name, value);
    const child = runNode(["-e", [
      'const toolPayload = Buffer.from(process.env.S7_SYNTHETIC_TOOL_PAYLOAD, "base64").toString("utf8");',
      "process.stdout.write(toolPayload);",
      "process.stderr.write(toolPayload);",
      "process.exitCode = 1;",
    ].join("\n")], { S7_SYNTHETIC_TOOL_PAYLOAD: Buffer.from(toolPayload).toString("base64") });
    expect(child.status).toBe(1);
    for (const inspect of [
      () => ({ ...goodEvidence, exitCode: child.status, stdout: child.stdout, stderr: child.stderr }),
      () => { throw Object.assign(new Error(toolPayload), { stdout: child.stdout, stderr: child.stderr }); },
      async () => { throw Object.assign(new Error(toolPayload), { code: "ETIMEDOUT", stdout: child.stdout, stderr: child.stderr }); },
    ]) {
      await rejected(verifySigningPlan({ root, manifest, expectedSignerSha256: signerPin, inspect }), verifyError);
    }
    const captured = [stdout, stderr, log, warn, error, output].flatMap(spy => spy.mock.calls)
      .map(args => args.map(String).join(" ")).join("\n");
    for (const value of variants) expect(captured.includes(value)).toBe(false);
    for (const file of [githubEnv!, githubOutput!, summary!]) expect(readFileSync(file, "utf8")).toBe("");
    for (const line of captured.split(/\r?\n/).filter(Boolean)) {
      expect(line).toMatch(new RegExp(`^(?:${codes.join("|")})(?: (?:${targets.map(target => target.id).join("|")}))?$`));
    }
  } finally {
    vi.unstubAllEnvs();
    for (const spy of [stdout, stderr, log, warn, error, output]) spy.mockRestore();
  }

  const { windows, steps } = workflow();
  const signer = steps.map(command).filter(command => /signtool[\s\S]*\bsign\b/i.test(command + referencedScripts(command)));
  expect(signer.length).toBeGreaterThan(0);
  const boundary = signer.map(command => command + "\n" + referencedScripts(command)).join("\n");
  expect(boundary).toMatch(/\bfinally\b/i);
  expect(boundary).toMatch(/(?:Remove-Item|unlink|rmSync|\.rm\()\b/i);
  expect(boundary).toMatch(/EV_SIGN_CLEANUP_FAILED/);
  expect(boundary).toMatch(/EV_SIGN_FAILED/);
  expect(boundary).toMatch(/RUNNER_TEMP/);
  expect(boundary).toMatch(/(?:Remove-Item|Remove-.*Certificate|certutil\s+-delstore|\.Remove\()[\s\S]*?(?:Cert:|cert|store)/i);
  expect(boundary).not.toMatch(/(?:console\.(?:log|error|warn)|Write-(?:Host|Output|Error)|echo)\b[^\n]*(?:stdout|stderr|SM_API_KEY|SM_CLIENT_CERT|\.message|\$_)/i);
  expect(windows.body + "\n" + boundary).not.toMatch(/(?:echo|Write-Output|Add-Content|appendFile)[^\n]*(?:SM_API_KEY|SM_CLIENT_CERT[^\s]*)[^\n]*GITHUB_(?:ENV|OUTPUT|STEP_SUMMARY)/i);
  for (const debug of ["0", "1"]) {
    const result = cli(["--root", root, "--expected-signer-sha256", signerPin], "linux", debug);
    expectCli(result, verifyError);
    for (const value of variants) expect((result.stdout + result.stderr).includes(value)).toBe(false);
  }
});

const auto = "ゲームキャプチャ（自動：フック失敗時は WGC へ安全フォールバック）";
const normal = "ウィンドウキャプチャ";
const stop = "自動モードを終了";
const policy = "アンチチートで保護されているゲームや、フックの署名・承認を確認できない場合は、WGC（Windows のウィンドウキャプチャ）に自動で切り替えます。";
const guard = "アンチチート保護のため、WGC を使用します。";
const unsignedHint = "フックの署名を確認できないため、WGC を使用します。";
const unavailableHint = "フックの利用条件を確認できないため、WGC を使用します。";
const displayHint = "映像が表示されない場合は、ゲームをウィンドウ表示またはボーダーレス表示に切り替えて、もう一度追加してください。";
const reopenHint = "対象のウィンドウを開き直し、再検出してから選択してください。";
const explanations = [guard, unsignedHint, unavailableHint, displayHint, reopenHint];
const options = [policy, ...explanations];
const legacyLabels = {
  idle: "", starting: "ゲームキャプチャを開始中…", hook_active: "ゲームキャプチャ中",
  wgc_starting: "WGC を開始中…", wgc_fallback: "WGC で安全にキャプチャ中",
  unavailable: "ゲームキャプチャを利用できません。",
} satisfies Record<GameCaptureStatus["state"], string>;
const reasons = [
  null, "unsupported_platform", "wgc_unavailable", "anti_cheat_guard", "unsigned_hook",
  "hook_unavailable", "hook_timeout", "process_exited",
] as const satisfies readonly GameCaptureStatus["reason"][];
const hints = new Map<string, string>([
  ["wgc_starting/anti_cheat_guard", guard], ["wgc_fallback/anti_cheat_guard", guard],
  ["wgc_starting/unsigned_hook", unsignedHint], ["wgc_fallback/unsigned_hook", unsignedHint],
  ["wgc_starting/hook_unavailable", unavailableHint], ["wgc_fallback/hook_unavailable", unavailableHint],
  ["unavailable/wgc_unavailable", displayHint], ["unavailable/process_exited", reopenHint],
]);

const capable: GameCaptureCapability = {
  available: true, wgcAvailable: true, hookAvailable: false, defaultMode: "auto", reason: null,
};
const video: VideoCaptureTarget = {
  id: "p5a3-window", kind: "window", sourceSpec: "wgc:window:0x1a",
  name: "Sample Game", width: 1280, height: 720,
};
const idle: GameCaptureStatus = { generation: 0, mode: "auto", state: "idle", reason: null };
const guarded: GameCaptureStatus = {
  generation: 7, mode: "auto", state: "wgc_fallback", reason: "anti_cheat_guard",
};
const dialog = () => screen.getByRole("dialog", { name: "ウィンドウを選択" });
const picker = () => within(dialog());
const trigger = () => screen.getByRole("button", { name: "ウィンドウ" });
const live = () => picker().getByRole("status", { name: "ゲームキャプチャ状態" });
const search = () => picker().getByRole("searchbox", { name: "ウィンドウを検索" });
const radio = (name: string) => picker().getByRole("radio", { name });
const add = () => picker().getByRole("button", { name: "追加" });
const choose = () => picker().getByRole("option", { name: /Sample Game/ });

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

async function desktop(capability = async () => capable) {
  const browser = createBrowserApi();
  const api = {
    ...browser, backend: "tauri" as const,
    listVideoTargets: vi.fn().mockResolvedValue([video]),
    getSystemCapabilities: async () => ({ ...await browser.getSystemCapabilities(), gameCaptureAvailable: true }),
    getGameCaptureCapability: vi.fn(capability),
    getGameCaptureStatus: vi.fn().mockResolvedValue(idle),
    startGameCapture: vi.fn<StudioApi["startGameCapture"]>().mockResolvedValue({
      ...idle, generation: 7, state: "starting",
    }),
    stopGameCapture: vi.fn().mockResolvedValue({ ...idle, generation: 7 }),
  };
  await resetStudio(api);
  return api;
}

async function openPicker(host?: HTMLElement) {
  const view = host ? render(<LayerPanel />, { container: host }) : render(<LayerPanel />);
  await act(async () => {
    trigger().focus();
    fireEvent.click(trigger());
  });
  return view;
}

async function click(element: HTMLElement) {
  await act(async () => { fireEvent.click(element); });
}

async function tick(ms = 250) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

function textNode(text: string) {
  return picker().queryByText(text, { exact: true });
}

function descriptions(element: HTMLElement) {
  const ids = (element.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean);
  expect(new Set(ids).size).toBe(ids.length);
  for (const id of ids) expect(document.getElementById(id), id).not.toBeNull();
  return ids;
}

function describedBy(element: HTMLElement, description: HTMLElement) {
  expect(description.id).not.toBe("");
  const ids = descriptions(element);
  expect(ids.at(-1)).toBe(description.id);
  return ids.slice(0, -1);
}

function hintsOnly(expected?: string) {
  for (const text of explanations) {
    if (text === expected) {
      const hint = picker().getByText(text, { exact: true });
      expect(hint.textContent).toBe(text);
      expect(hint).toBeVisible();
      expect(live().nextElementSibling).toBe(hint);
      expect(hint.closest('[role="status"], [aria-live]')).toBeNull();
      expect(hint).not.toHaveAttribute("aria-hidden");
      expect(hint).not.toHaveAttribute("role");
      expect(hint.tabIndex).toBe(-1);
      describedBy(live(), hint);
    } else {
      expect(textNode(text)).not.toBeInTheDocument();
    }
  }
}

it("p5a3_picker_keeps_exact_legacy_labels_and_explains_wgc_policy", async () => {
  vi.useFakeTimers();
  const api = await desktop();
  expect(api).not.toHaveProperty("getGameCaptureDetailsV2");
  const view = await openPicker();
  await click(radio(auto));
  expect(radio(auto)).toHaveAccessibleName(auto);
  expect(radio(normal)).toHaveAccessibleName(normal);
  for (const label of [auto, normal]) {
    expect(picker().getByText(label, { exact: true }).textContent).toBe(label);
  }
  const guidance = textNode(policy);
  expect.soft(guidance).toBeVisible();
  if (guidance) {
    expect(guidance.closest('[role="status"], [aria-live]')).toBeNull();
    describedBy(radio(auto), guidance);
  }
  let combinations = 0;
  let explained = 0;
  for (const state of Object.keys(legacyLabels) as GameCaptureStatus["state"][]) {
    for (const reason of reasons) {
      api.getGameCaptureStatus.mockResolvedValue({ ...guarded, state, reason });
      await tick();
      const label = `${state}/${reason}`;
      expect.soft(live().textContent, label).toBe(legacyLabels[state]);
      const expected = hints.get(label);
      for (const text of explanations) {
        const node = textNode(text);
        if (expected === text) {
          expect.soft(node, label).toBeVisible();
          if (node) expect.soft(node.textContent, label).toBe(text);
        } else expect.soft(node, label).not.toBeInTheDocument();
      }
      if (expected) explained += 1;
      combinations += 1;
    }
  }
  expect(combinations).toBe(48);
  expect(explained).toBe(8);
  api.getGameCaptureStatus.mockResolvedValue(guarded);
  await tick();
  expect(picker().getByText(stop, { exact: true }).textContent).toBe(stop);
  expect(picker().getAllByRole("radio")).toEqual([radio(normal), radio(auto)]);
  expect(picker().queryByRole("switch")).not.toBeInTheDocument();
  expect(picker().queryByRole("checkbox")).not.toBeInTheDocument();
  expect(picker().queryByRole("combobox")).not.toBeInTheDocument();
  await click(radio(normal));
  for (const text of options) expect(textNode(text)).not.toBeInTheDocument();
  view.unmount();

  for (const capability of [
    async () => ({ ...capable, available: false, wgcAvailable: false, reason: "unsupported_platform" } as const),
    async () => { throw new Error("synthetic capability error"); },
  ]) {
    const limited = await desktop(capability);
    limited.getGameCaptureStatus.mockResolvedValue(guarded);
    const unsupported = await openPicker();
    for (const text of options) expect(textNode(text)).not.toBeInTheDocument();
    expect(picker().queryByRole("radio", { name: auto })).not.toBeInTheDocument();
    unsupported.unmount();
  }
  const browser = createBrowserApi();
  vi.spyOn(browser, "listVideoTargets").mockResolvedValue([video]);
  await resetStudio(browser);
  const web = await openPicker();
  for (const text of options) expect(textNode(text)).not.toBeInTheDocument();
  expect(picker().queryByRole("radio", { name: auto })).not.toBeInTheDocument();
  web.unmount();

  const oldHost = await desktop();
  oldHost.getGameCaptureStatus.mockResolvedValue(guarded);
  const v2 = vi.fn().mockRejectedValue(new Error("synthetic unavailable v2 IPC"));
  await act(async () => { useStudio.setState({ api: { ...oldHost, getGameCaptureDetailsV2: v2 } }); });
  await openPicker();
  await click(radio(auto));
  expect(v2).toHaveBeenCalled();
  hintsOnly(guard);
});

async function tabCycle(user: ReturnType<typeof userEvent.setup>) {
  search().focus();
  const order = [search()];
  for (let i = 0; i < 30; i += 1) {
    await user.tab();
    const focused = document.activeElement as HTMLElement;
    expect(dialog()).toContainElement(focused);
    if (focused === search()) return order;
    expect(order).not.toContain(focused);
    order.push(focused);
  }
  throw new Error("Focus did not return to the search field");
}

it("p5a3_picker_keeps_focus_and_ignores_stale_fallback_explanations", async () => {
  vi.useFakeTimers();
  const api = await desktop();
  const detailsV2 = vi.fn().mockResolvedValue({
    schemaVersion: 2, supportedGraphicsApis: ["dx11", "dx12", "vulkan"],
    vulkanLayer: "ready", status: { ...guarded, reason: "hook_timeout" }, frame: null,
  });
  await act(async () => { useStudio.setState({ api: { ...api, getGameCaptureDetailsV2: detailsV2 } }); });
  api.getGameCaptureStatus.mockResolvedValue({ ...guarded, reason: "hook_timeout" });
  const view = await openPicker();
  await click(radio(auto));
  const descBefore = descriptions(radio(auto));
  const guidance = picker().getByText(policy, { exact: true });
  const priorRadioIds = describedBy(radio(auto), guidance);
  expect(descBefore).toContain(guidance.id);
  expect(priorRadioIds.map(id => document.getElementById(id)?.textContent).join(" ")).toContain("対応 API：DirectX 11 / DirectX 12 / Vulkan");
  expect(priorRadioIds.map(id => document.getElementById(id)?.textContent).join(" ")).toContain("HDR 映像は自動で SDR に変換されます。");
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  const before = await tabCycle(user);
  const region = live();
  const oldStatusIds = descriptions(region);
  search().focus();
  api.getGameCaptureStatus.mockResolvedValue(guarded);
  await tick();
  expect(search()).toHaveFocus();
  expect(live()).toBe(region);
  expect(picker().getAllByRole("status", { name: "ゲームキャプチャ状態" })).toEqual([region]);
  expect(dialog().querySelectorAll('[aria-live="polite"]')).toHaveLength(1);
  expect(region).toHaveAttribute("aria-live", "polite");
  expect(region).toHaveAttribute("aria-atomic", "true");
  hintsOnly(guard);
  expect(describedBy(region, picker().getByText(guard, { exact: true }))).toEqual(oldStatusIds);
  expect(await tabCycle(user)).toEqual(before);
  expect(describedBy(radio(auto), guidance)).toEqual(priorRadioIds);

  const mutations: MutationRecord[] = [];
  const watcher = new MutationObserver(records => mutations.push(...records));
  watcher.observe(region, { subtree: true, childList: true, characterData: true, attributes: true });
  try {
    api.getGameCaptureStatus.mockImplementation(async () => ({ ...guarded }));
    await tick(750);
    expect(watcher.takeRecords()).toEqual([]);
    expect(mutations).toEqual([]);
  } finally {
    watcher.disconnect();
  }

  const late = deferred<GameCaptureStatus>();
  api.getGameCaptureStatus.mockReturnValueOnce(late.promise);
  await tick();
  const stopping = deferred<GameCaptureStatus>();
  api.stopGameCapture.mockReturnValueOnce(stopping.promise);
  const stopButton = picker().getByRole("button", { name: stop });
  stopButton.focus();
  await click(stopButton);
  expect(stopButton).toBeDisabled();
  hintsOnly();
  descriptions(region);
  await click(stopButton);
  expect(api.stopGameCapture).toHaveBeenCalledTimes(1);
  api.getGameCaptureStatus.mockResolvedValue({ ...idle, generation: 7 });
  await act(async () => { stopping.resolve({ ...idle, generation: 7 }); });
  expect(region.textContent).toBe("");
  expect(search()).toHaveFocus();
  await act(async () => { late.resolve(guarded); });
  hintsOnly();

  const previous = deferred<GameCaptureStatus>();
  api.getGameCaptureStatus.mockImplementation(() => previous.promise);
  await tick();
  const newGeneration = { ...guarded, generation: 8, reason: "unsigned_hook" } as const;
  const replacementPoll = vi.fn().mockResolvedValue(newGeneration);
  await act(async () => { useStudio.setState({ api: { ...api, getGameCaptureStatus: replacementPoll } }); });
  await act(async () => { previous.resolve(guarded); });
  hintsOnly(unsignedHint);
  replacementPoll.mockResolvedValueOnce(guarded);
  await tick();
  hintsOnly(unsignedHint);
  expect(search()).toHaveFocus();
  expect(live()).toBe(region);
  const stale = deferred<GameCaptureStatus>();
  replacementPoll.mockReturnValueOnce(stale.promise);
  await tick();
  view.unmount();
  await act(async () => { stale.resolve(guarded); });
  expect(screen.queryByRole("status", { name: "ゲームキャプチャ状態" })).not.toBeInTheDocument();

  replacementPoll.mockResolvedValue({ ...idle, generation: 8 });
  const previousWidth = document.documentElement.style.width;
  const previousFont = document.documentElement.style.fontSize;
  document.documentElement.style.width = "320px";
  document.documentElement.style.fontSize = "200%";
  vi.stubGlobal("innerWidth", 320);
  vi.stubGlobal("matchMedia", vi.fn((media: string) => ({
    media, matches: /^\(forced-colors:\s*active\)$/.test(media), onchange: null,
    addListener: vi.fn(), removeListener: vi.fn(), addEventListener: vi.fn(),
    removeEventListener: vi.fn(), dispatchEvent: vi.fn(),
  })));
  try {
    await act(async () => { window.dispatchEvent(new Event("resize")); });
    await openPicker();
    await click(radio(auto));
    await click(choose());
    expect(add()).toBeVisible();
    expect(add()).toBeEnabled();
    expect(picker().getByText(policy, { exact: true })).toBeVisible();
    hintsOnly();
    expectPolicyWrapping(picker().getByText(policy, { exact: true }));
    // Text and accessible descriptions carry the policy even under a forced-color palette.
    expect(radio(auto)).toHaveAccessibleDescription(expect.stringContaining(policy));
    replacementPoll.mockResolvedValue({ ...newGeneration, state: "unavailable", reason: "process_exited" });
    await tick();
    hintsOnly(reopenHint);
    expectPolicyWrapping(picker().getByText(reopenHint, { exact: true }));
    expect(live()).toHaveAccessibleDescription(expect.stringContaining(reopenHint));
    expect(add()).toBeVisible();
    const list = picker().getByRole("listbox", { name: "開いているウィンドウ" });
    await act(async () => {
      fireEvent.keyDown(list, { key: "Enter", isComposing: true });
      fireEvent.keyDown(list, { key: "Enter", keyCode: 229 });
    });
    expect(api.startGameCapture).not.toHaveBeenCalled();
    await act(async () => { fireEvent.keyDown(search(), { key: "Escape" }); });
    expect(screen.queryByRole("dialog", { name: "ウィンドウを選択" })).not.toBeInTheDocument();
    expect(trigger()).toHaveFocus();
  } finally {
    vi.unstubAllGlobals();
    document.documentElement.style.width = previousWidth;
    document.documentElement.style.fontSize = previousFont;
  }
});

function expectPolicyWrapping(hint: HTMLElement) {
  // This DOM test can detect rules that force clipping or prevent wrapping.
  // Viewport geometry and native forced-colors rendering are exercised in S8.
  for (let element: HTMLElement | null = hint; element && element !== dialog(); element = element.parentElement) {
    const style = getComputedStyle(element);
    expect(style.whiteSpace).not.toMatch(/^(?:nowrap|pre)$/);
    expect(style.overflowX).not.toMatch(/^(?:scroll|clip)$/);
    expect(element.className).not.toMatch(/(?:^|\s)(?:[^\s]+:)?(?:truncate|whitespace-nowrap|overflow-x-scroll|line-clamp-\d+)(?=\s|$)/);
  }
}

it("p5a3_operations_doc_covers_roles_codes_and_contains_no_secrets", () => {
  const doc = readFileSync(resolve(repo, "docs/game-capture-signing-and-anticheat.md"), "utf8");
  const sections = Array.from(doc.matchAll(/^#{1,6}\s+(.+)$/gm));
  const releaseHeading = /リリース担当|release (?:operator|owner|manager)/i;
  const vendorHeading = /ベンダー申請担当|vendor (?:submission|approval)/i;
  const viewerHeading = /配信者|streamer/i;
  function section(heading: RegExp) {
    const index = sections.findIndex(match => heading.test(match[1]!));
    expect(index, heading.source).toBeGreaterThanOrEqual(0);
    const entry = sections[index]!;
    const depth = entry[0].match(/^#+/)![0].length;
    const end = sections.slice(index + 1).find(match => match[0].match(/^#+/)![0].length <= depth);
    return doc.slice(entry.index, end?.index);
  }
  const release = section(releaseHeading);
  const vendor = section(vendorHeading);
  const streamer = section(viewerHeading);
  const listedCodes = new Set(doc.match(/\bEV_SIGN_[A-Z_]+\b/g));
  expect(listedCodes).toEqual(new Set(codes));
  for (const name of [...secrets, ...vars, "windows-ev-signing", "windows-unsigned", "require_ev_signing",
    "KeyLocker", "KSP", "RFC 3161", "SHA-256", "verify-ev-signing.mjs"]) expect(release).toContain(name);
  for (const target of targets) expect(release).toContain(target.id);
  expect(release).toMatch(/(?:許可|保護|allow|restrict|protect)[^\r\n]*(?:ref|main)|(?:ref|main)[^\r\n]*(?:許可|保護|allow|restrict|protect)/i);
  expect(release).toMatch(/(?:tag|タグ)[^\r\n]*(?:保護|制限|rule|protect|restrict)/i);
  expect(release).toMatch(/(?:境界|boundary)/i);
  expect(release).toMatch(/FLAT_EV_SIGNING_ENFORCED[\s\S]{0,500}\btrue\b/);
  expect(release).toMatch(/(?:未署名|unsigned)[^\r\n]*(?:公開|release|publish)/i);
  expect(release).toMatch(/(?:漏洩|漏えい|leak|compromis)[\s\S]{0,600}(?:ローテーション|交換|再発行|rotat|revok)/i);
  expect(release).toMatch(/(?:TSA|タイムスタンプ)[^\r\n]*(?:障害|失敗|fail|outage)[^\r\n]*(?:失敗|非公開|fail|block|停止)/i);
  expect(doc).toMatch(/(?:稼働中|実行中|runtime|while running)[^\r\n]*(?:再評価|re-evaluat)[^\r\n]*(?:未実装|将来|後続|future|not implemented)/i);
  for (const id of ["easy_anti_cheat", "easy_anti_cheat_eos", "battleye", "riot_vanguard", "ricochet",
    "faceit_ac", "nprotect_gameguard", "xigncode3", "ea_javelin"]) {
    expect(vendor).toMatch(new RegExp(`\\b${id}\\b`));
  }
  expect(vendor).toMatch(/(?:\bv1\b|版\s*1\b|version\s*1\b|catalogVersion\s*[:=]\s*1\b)/i);
  for (const text of ["KernelBlock", "PendingVendorApproval", "WgcOnly", "Approved", "SHA-256", "WGC"]) {
    expect(vendor).toContain(text);
  }
  expect(vendor).toMatch(/(?:有効期限|expiry|expiration)/i);
  expect(vendor).toMatch(/(?:取消|撤回|revocation)/i);
  for (const item of [
    /公式[^\r\n]*(?:窓口|連絡先)|official[^\r\n]*(?:channel|contact)/i,
    /(?:arch|アーキテクチャ)/i, /(?:Windows|OS)/i, /API/i, /(?:タイトル|title)/i,
    /(?:EV[\s\S]{0,80}(?:発行者|issuer)|(?:発行者|issuer)[\s\S]{0,80}EV)/i,
    /(?:指紋|fingerprint)/i, /(?:タイムスタンプ|timestamp)/i, /(?:fixture|フィクスチャ)/i,
    /(?:ログ|logs?)/i, /(?:連絡先|contact)/i, /P12/i, /(?:未承認|pending)/i,
  ]) expect(vendor).toMatch(item);
  for (const text of ["ウィンドウ", "自動", "追加", "未署名", "保護", "未承認", "WGC", "ボーダーレス", "再検出"]) {
    expect(streamer).toContain(text);
  }
  expect(streamer).toMatch(/未対応|非対応|利用できない/);
  expect(doc).not.toMatch(/\b[0-9a-f]{64}\b|-----BEGIN|(?:^|[^A-Za-z0-9+/])[A-Za-z0-9+/]{40,}={0,2}(?![A-Za-z0-9+/])/im);
  expect(doc).not.toMatch(/(?:^|[^A-Za-z0-9_-])[A-Za-z0-9_-]{40,}={0,2}(?![A-Za-z0-9_-])/m);
  for (const value of secretForms(credential)) expect(doc.includes(value)).toBe(false);
});
