import { createHash } from "node:crypto";
import {
  mkdirSync,
  readdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SEMVER_MAX_LENGTH = 128;
const U64_MAX = 18446744073709551615n;

function validIdentifier(value) {
  return value.length > 0 && /^[A-Za-z0-9-]+$/.test(value);
}

function validNumericIdentifier(value) {
  if (!/^[0-9]+$/.test(value)) return false;
  if (value.length > 1 && value.startsWith("0")) return false;
  return BigInt(value) <= U64_MAX;
}

function validSemVer(value) {
  if (
    typeof value !== "string" ||
    value.length === 0 ||
    value.length > SEMVER_MAX_LENGTH ||
    !/^[\x00-\x7f]*$/.test(value)
  ) {
    return false;
  }
  let core = value.startsWith("v") ? value.slice(1) : value;
  const plus = core.indexOf("+");
  if (plus !== -1) {
    const build = core.slice(plus + 1);
    if (!build.split(".").every(validIdentifier)) return false;
    core = core.slice(0, plus);
  }
  const dash = core.indexOf("-");
  if (dash !== -1) {
    const prerelease = core.slice(dash + 1);
    const identifiers = prerelease.split(".");
    if (identifiers.length === 0) return false;
    for (const id of identifiers) {
      if (!validIdentifier(id)) return false;
      if (/^[0-9]+$/.test(id) && !validNumericIdentifier(id)) return false;
    }
    core = core.slice(0, dash);
  }
  const parts = core.split(".");
  return (
    parts.length === 3 &&
    parts.every((part) => validNumericIdentifier(part))
  );
}

function baseName(filename) {
  const normalized = String(filename).replace(/\\/g, "/");
  const index = normalized.lastIndexOf("/");
  return index === -1 ? normalized : normalized.slice(index + 1);
}

export function resolvePlatformTarget(filename) {
  if (typeof filename !== "string") return null;
  const name = baseName(filename).toLowerCase();
  const arm64 = name.includes("aarch64") || name.includes("arm64");
  const amd64 = name.includes("x86_64") || name.includes("amd64");
  const x64 = amd64 || name.includes("x64");
  if (name.endsWith(".dmg")) {
    if (arm64 && x64) return null;
    if (arm64) return "darwin-aarch64";
    return x64 ? "darwin-x86_64" : null;
  }
  if (arm64) return null;
  if (name.endsWith("-setup.exe") || name.endsWith(".msi")) {
    return x64 ? "windows-x86_64" : null;
  }
  if (name.endsWith(".appimage") || name.endsWith(".deb")) {
    return amd64 ? "linux-x86_64" : null;
  }
  return null;
}

function platformPriority(filename, target) {
  const name = baseName(filename).toLowerCase();
  if (target === "windows-x86_64") {
    return name.endsWith("-setup.exe") ? 0 : 1;
  }
  if (target === "linux-x86_64") {
    return name.endsWith(".appimage") ? 0 : 1;
  }
  return 0;
}

function sha256Hex(data) {
  return createHash("sha256").update(data).digest("hex");
}

function normalizeFile(file) {
  if (typeof file === "string") {
    return { name: baseName(file), path: file };
  }
  if (file && typeof file === "object") {
    const content =
      typeof file.content !== "undefined"
        ? file.content
        : typeof file.data !== "undefined"
          ? file.data
          : typeof file.buffer !== "undefined"
            ? file.buffer
            : undefined;
    if (typeof file.path === "string") {
      return {
        name:
          typeof file.name === "string" && file.name.length > 0
            ? baseName(file.name)
            : baseName(file.path),
        path: file.path,
        buffer: content,
      };
    }
    if (typeof file.name === "string" && typeof content !== "undefined") {
      return { name: baseName(file.name), buffer: content };
    }
  }
  throw new TypeError("files entries must be paths or {name, path/content}");
}

export function buildUpdateManifest({
  version,
  repo,
  tag,
  files,
  notes,
  pubDate,
} = {}) {
  if (!validSemVer(version)) {
    throw new Error(`Invalid version: ${String(version)}`);
  }
  if (
    typeof repo !== "string" ||
    !/^[^/\s]+\/[^/\s]+$/.test(repo)
  ) {
    throw new Error(`Invalid repo: ${String(repo)}`);
  }
  if (typeof tag !== "string" || tag.length === 0) {
    throw new Error("tag is required");
  }
  if (!Array.isArray(files) || files.length === 0) {
    throw new Error("files must be a non-empty array");
  }
  if (notes !== undefined && notes !== null && typeof notes !== "string") {
    throw new TypeError("notes must be a string");
  }
  if (
    pubDate !== undefined &&
    pubDate !== null &&
    typeof pubDate !== "string"
  ) {
    throw new TypeError("pubDate must be a string");
  }

  const names = new Set();
  const normalizedFiles = files.map((file) => {
    const normalized = normalizeFile(file);
    if (names.has(normalized.name)) {
      throw new Error(`Duplicate artifact basename: ${normalized.name}`);
    }
    names.add(normalized.name);
    return normalized;
  });
  normalizedFiles.sort((a, b) =>
    a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
  );

  const entries = normalizedFiles.map(({ name, path: filePath, buffer }) => {
    return {
      name,
      sha256: sha256Hex(buffer === undefined ? readFileSync(filePath) : buffer),
      target: resolvePlatformTarget(name),
    };
  });

  const selected = new Map();
  for (const entry of entries) {
    if (!entry.target) continue;
    const priority = platformPriority(entry.name, entry.target);
    const current = selected.get(entry.target);
    if (!current || priority < current.priority) {
      selected.set(entry.target, { ...entry, priority });
    }
  }
  if (selected.size === 0) {
    throw new Error("No supported platform artifacts found");
  }

  const platforms = {};
  for (const target of [...selected.keys()].sort()) {
    const entry = selected.get(target);
    platforms[target] = {
      url: `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(entry.name)}`,
      sha256: entry.sha256,
    };
  }

  const manifest = {
    version,
    ...(typeof notes === "string" ? { notes } : {}),
    ...(typeof pubDate === "string" ? { pub_date: pubDate } : {}),
    platforms,
  };

  const sums = entries
    .map((entry) => `${entry.sha256}  ${entry.name}`)
    .join("\n");
  const sumsText = sums.length > 0 ? `${sums}\n` : "";

  const result = { manifest, sums: sumsText };
  for (const alias of ["sha256Sums", "sha256sums", "sumsText"]) {
    Object.defineProperty(result, alias, {
      value: sumsText,
      enumerable: false,
      configurable: true,
    });
  }
  return result;
}

function walkFiles(directory) {
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const fullPath = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkFiles(fullPath));
    } else if (entry.isFile()) {
      files.push(fullPath);
    }
  }
  return files;
}

function parseCliArgs(argv) {
  const options = {};
  const flags = new Map([
    ["--version", "version"],
    ["--repo", "repo"],
    ["--tag", "tag"],
    ["--dir", "dir"],
    ["--out-manifest", "outManifest"],
    ["--out-sums", "outSums"],
    ["--notes", "notes"],
    ["--pub-date", "pubDate"],
  ]);
  for (let i = 0; i < argv.length; i += 1) {
    const argument = argv[i];
    let flag = argument;
    let value;
    const equals = argument.indexOf("=");
    if (argument.startsWith("--") && equals !== -1) {
      flag = argument.slice(0, equals);
      value = argument.slice(equals + 1);
    }
    const key = flags.get(flag);
    if (!key) {
      throw new Error(`Unknown option: ${flag}`);
    }
    if (typeof value === "undefined") {
      i += 1;
      if (i >= argv.length) {
        throw new Error(`Missing value for ${flag}`);
      }
      value = argv[i];
    }
    options[key] = value;
  }
  return options;
}

function normalizePathKey(p) {
  return path.resolve(p).normalize("NFKC").toUpperCase().toLowerCase();
}

function runCli() {
  const options = parseCliArgs(process.argv.slice(2));
  if (!options.version) throw new Error("--version is required");
  if (!options.repo) throw new Error("--repo is required");
  const normalizedVersion = options.version.replace(/^v/, "");
  const tag = options.tag || `v${normalizedVersion}`;
  const directory = path.resolve(options.dir ?? ".");
  const outManifest = path.resolve(
    options.outManifest ?? path.join(directory, "latest.json"),
  );
  const outSums = path.resolve(
    options.outSums ?? path.join(directory, "SHA256SUMS.txt"),
  );
  const outputKeys = new Set([normalizePathKey(outManifest), normalizePathKey(outSums)]);
  if (outputKeys.size === 1) {
    throw new Error(
      `--out-manifest and --out-sums resolve to the same path: ${outManifest}`,
    );
  }
  if (!statSync(directory).isDirectory()) {
    throw new Error(`Not a directory: ${directory}`);
  }
  const files = walkFiles(directory)
    .filter((filePath) => !outputKeys.has(normalizePathKey(filePath)))
    .filter((file) => path.basename(file) !== "latest.json")
    .filter((file) => path.basename(file) !== "SHA256SUMS.txt");

  const { manifest, sums } = buildUpdateManifest({
    version: options.version,
    repo: options.repo,
    tag,
    files,
    ...(options.notes !== undefined ? { notes: options.notes } : {}),
    pubDate: options.pubDate ?? new Date().toISOString(),
  });

  mkdirSync(path.dirname(outManifest), { recursive: true });
  mkdirSync(path.dirname(outSums), { recursive: true });
  writeFileSync(outManifest, `${JSON.stringify(manifest, null, 2)}\n`);
  writeFileSync(outSums, sums);
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath && fileURLToPath(import.meta.url) === invokedPath) {
  try {
    runCli();
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  }
}
