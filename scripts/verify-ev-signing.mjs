import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { lstatSync, readdirSync, readFileSync } from "node:fs";
import { isAbsolute, join, resolve } from "node:path";
import { isDeepStrictEqual, parseArgs } from "node:util";

const config = "EV_SIGN_CONFIG_INVALID";
const target = "EV_SIGN_TARGET_INVALID";
const verification = "EV_SIGN_VERIFY_FAILED";
function fail(code) {
  throw Object.assign(new Error(code), { code });
}

const exact = (value, keys) => value !== null && typeof value === "object" &&
  !Array.isArray(value) && Reflect.ownKeys(value).length === keys.length &&
  keys.every(key => Object.hasOwn(value, key));
export const validPin = pin => typeof pin === "string" && /^[0-9a-f]{64}$/i.test(pin);

// Read untrusted input once. Getter and Proxy errors must never reach the caller.
function readInput(read) {
  try { return read(); } catch { fail(config); }
}

export function decideSigningMode(input) {
  const { eligible, requireEvSigning, flags, configValid } = readInput(() => {
    if (!exact(input, ["eligible", "requireEvSigning", "credentialsPresent", "configValid"])) fail(config);
    const { eligible, requireEvSigning, credentialsPresent, configValid } = input;
    // Exact keys reject inner holes and extras; length rejects trailing holes.
    // Read by index: an iterator can be overridden.
    if (!Array.isArray(credentialsPresent) || credentialsPresent.length !== 3 ||
        !isDeepStrictEqual(Reflect.ownKeys(credentialsPresent), ["0", "1", "2", "length"])) fail(config);
    const flags = [credentialsPresent[0], credentialsPresent[1], credentialsPresent[2]];
    return { eligible, requireEvSigning, flags, configValid };
  });
  if ([eligible, requireEvSigning, configValid, ...flags].some(v => typeof v !== "boolean")) fail(config);
  if (!eligible && (requireEvSigning || flags.some(Boolean))) fail("EV_SIGN_CONTEXT_DENIED");
  if (!requireEvSigning && !flags.some(Boolean)) return "unsigned";
  if (!flags.every(Boolean) || !configValid) fail(config);
  return "required";
}

// Independent allowlist. The repository manifest cannot widen the scope of signing.
const targets = [
  { id: "app", path: "payload/flat-studio.exe" },
  { id: "capture-helper", path: "review/flat_game_capture_helper.exe" },
  { id: "capture-hook", path: "review/VkLayerFlatStreamCapture.dll" },
  { id: "msi", path: "installers/flat-stream-x64.msi" },
  { id: "nsis", path: "installers/flat-stream-x64-setup.exe" },
];

export function readManifest() {
  try {
    const raw = readFileSync(new URL("./windows-signing-targets.json", import.meta.url), "utf8");
    const manifest = JSON.parse(raw);
    // Every allowed string is whitespace-free ASCII. Require canonical keys and
    // values in the source too, so JSON.parse cannot hide duplicate keys.
    if (raw.replace(/\s/g, "") !== JSON.stringify(manifest)) fail(target);
    if (!isDeepStrictEqual(manifest, { schemaVersion: 1, targets })) fail(target);
    return manifest;
  } catch { fail(target); }
}

export const sha256 = path => createHash("sha256").update(readFileSync(path)).digest("hex");

function metadata(path) {
  const stat = lstatSync(path);
  return {
    type: stat.isDirectory() ? "directory" : stat.isFile() ? "file" : "other",
    nlink: stat.nlink, size: stat.size, reparse: stat.isSymbolicLink(),
  };
}

export function snapshot(root, manifest, probe = metadata, payloadOnly = false) {
  try {
    if (!isAbsolute(root) || resolve(root) !== root ||
        !isDeepStrictEqual(manifest, { schemaVersion: 1, targets })) fail(target);
    const roles = payloadOnly ? targets.slice(0, 3) : targets;
    function directory(path, names) {
      const info = probe(path);
      if (info.reparse !== false || info.type !== "directory" ||
          !isDeepStrictEqual(readdirSync(path).sort(), names.sort())) fail(target);
    }
    const folders = [...new Set(roles.map(row => row.path.split("/")[0]))];
    directory(root, folders);
    for (const folder of folders) {
      directory(join(root, folder), roles.filter(row => row.path.startsWith(folder + "/"))
        .map(row => row.path.split("/")[1]));
    }
    const files = roles.map(({ id, path }) => {
      const absolute = join(root, path);
      const info = probe(absolute);
      if (info.reparse !== false || info.type !== "file" || info.nlink !== 1 ||
          !Number.isSafeInteger(info.size) || info.size <= 0) fail(target);
      return { id, absolute, hash: sha256(absolute) };
    });
    if (new Set(files.map(f => f.hash)).size !== files.length) fail(target);
    return files;
  } catch { fail(target); }
}

const checks = ["formatOk", "embedded", "codeSigningEku", "evPolicy", "fileDigestSha256", "trustedRfc3161Sha256"];

async function verify({ root, manifest, expectedSignerSha256: pin, inspect, probe }, payloadOnly) {
  if (!validPin(pin)) fail(config);
  const files = snapshot(root, manifest, probe, payloadOnly);
  try {
    for (const { id, absolute, hash } of files) {
      if (sha256(absolute) !== hash) fail(verification);
      const result = await inspect(absolute, id);
      if (!exact(result, ["exitCode", "primaryCount", "signerSha256", ...checks])) fail(verification);
      // Read each property once, so a getter cannot change a value after it was checked.
      const { exitCode, primaryCount, signerSha256 } = result;
      const passed = checks.map(key => result[key]);
      if (exitCode !== 0 || primaryCount !== 1 ||
          !validPin(signerSha256) || signerSha256.toLowerCase() !== pin.toLowerCase() ||
          !passed.every(value => value === true) || sha256(absolute) !== hash) fail(verification);
    }
    if (!isDeepStrictEqual(snapshot(root, manifest, probe, payloadOnly), files)) fail(verification);
    return files;
  } catch { fail(verification); }
}

export async function verifySigningPlan(plan) {
  const input = readInput(() => {
    const required = ["root", "manifest", "expectedSignerSha256", "inspect"];
    // Only probe is optional.
    if (!exact(plan, required) && !exact(plan, [...required, "probe"])) fail(config);
    const { root, manifest, expectedSignerSha256, inspect, probe } = plan;
    if (typeof inspect !== "function" || (probe !== undefined && typeof probe !== "function")) fail(config);
    return { root, manifest, expectedSignerSha256, inspect, probe };
  });
  try {
    await verify(input, false);
  } catch (error) {
    fail([config, target].includes(error?.code) ? error.code : verification);
  }
  return "verified";
}

function windowsInspect(path, id) {
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    /^(ProgramFiles(\(x86\))?|SystemRoot|WINDIR|TEMP|TMP|USERPROFILE|APPDATA|LOCALAPPDATA|PATH)$/i.test(key)));

  const result = spawnSync(join(process.env.ProgramFiles, "PowerShell/7/pwsh.exe"),
    ["-NoProfile", "-NonInteractive", "-File", join(import.meta.dirname, "inspect-ev.ps1"), path, id],
    { env, timeout: 90000, maxBuffer: 8192, encoding: "utf8", windowsHide: true });
  if (result.error || result.status !== 0 || result.stderr) fail(verification);
  return JSON.parse(result.stdout);
}

export async function verifyWindows(root, pin, payloadOnly = false) {
  if (process.platform !== "win32") fail(verification);
  return verify({ root, manifest: readManifest(), expectedSignerSha256: pin, inspect: windowsInspect }, payloadOnly);
}

if (import.meta.main) {
  let code = config;
  try {
    const { values, tokens } = parseArgs({ tokens: true, options: {
      root: { type: "string" }, "expected-signer-sha256": { type: "string" },
    } });
    const pin = values["expected-signer-sha256"];
    if (tokens.length !== 2 || !validPin(pin) || !values.root || !isAbsolute(values.root)) fail(config);
    code = verification;
    await verifyWindows(values.root, pin);
    code = "EV_SIGN_VERIFIED";
  } catch (error) {
    if (error.code === target) code = target;
    process.exitCode = 1;
  }
  process.stdout.write(code + "\n");
}
