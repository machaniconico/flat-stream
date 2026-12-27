import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildUpdateManifest,
  resolvePlatformTarget,
} from "../../scripts/generate-update-manifest.mjs";

const tempDirs: string[] = [];

function tempDirectory(): string {
  const directory = mkdtempSync(path.join(tmpdir(), "flat-stream-manifest-"));
  tempDirs.push(directory);
  return directory;
}

function tempFiles(
  files: Record<string, string>,
  directory = tempDirectory(),
): string[] {
  return Object.entries(files).map(([name, content]) => {
    const filePath = path.join(directory, name);
    mkdirSync(path.dirname(filePath), { recursive: true });
    writeFileSync(filePath, content);
    return filePath;
  });
}

const sha256 = (value: string) =>
  createHash("sha256").update(value).digest("hex");

const manifestScript = path.resolve("scripts/generate-update-manifest.mjs");

function runManifestCli(cwd: string, ...args: string[]) {
  const stderrPath = path.join(tempDirectory(), "stderr.log");
  const stderrFd = openSync(stderrPath, "w");
  try {
    const result = spawnSync(
      process.execPath,
      [
        manifestScript,
        "--version",
        "v0.4.0",
        "--repo",
        "machaniconico/flat-stream",
        ...args,
      ],
      { cwd, stdio: ["ignore", "ignore", stderrFd] },
    );
    if (result.error) throw result.error;
    return { status: result.status, stderr: readFileSync(stderrPath, "utf8") };
  } finally {
    closeSync(stderrFd);
  }
}

afterEach(() => {
  for (const directory of tempDirs.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

describe("resolvePlatformTarget", () => {
  it("resolves Windows installer artifacts", () => {
    expect(resolvePlatformTarget("Flat Stream_0.4.0_x64-setup.exe")).toBe(
      "windows-x86_64",
    );
    expect(resolvePlatformTarget("Flat Stream_0.4.0_x64_en-US.msi")).toBe(
      "windows-x86_64",
    );
    expect(resolvePlatformTarget("C:\\build\\Flat Stream_0.4.0_x64-setup.exe")).toBe(
      "windows-x86_64",
    );
  });

  it("resolves Linux installer artifacts", () => {
    expect(resolvePlatformTarget("flat-stream_0.4.0_amd64.AppImage")).toBe(
      "linux-x86_64",
    );
    expect(resolvePlatformTarget("flat-stream_0.4.0_amd64.deb")).toBe(
      "linux-x86_64",
    );
  });

  it("requires an x86_64 marker and excludes ARM64 from Windows and Linux targets", () => {
    for (const name of [
      "app_arm64-setup.exe",
      "app_aarch64_x64.msi",
      "app.msi",
      "app_aarch64.AppImage",
      "app_arm64_amd64.deb",
      "app_x64.deb",
      "app.deb",
    ]) {
      expect(resolvePlatformTarget(name), name).toBeNull();
    }
    expect(resolvePlatformTarget("app_x86_64.msi")).toBe("windows-x86_64");
    expect(resolvePlatformTarget("app_amd64.msi")).toBe("windows-x86_64");
    expect(resolvePlatformTarget("app_x86_64.deb")).toBe("linux-x86_64");
  });

  it("resolves macOS artifacts by architecture", () => {
    expect(resolvePlatformTarget("flat-stream_0.4.0_aarch64.dmg")).toBe(
      "darwin-aarch64",
    );
    expect(resolvePlatformTarget("flat-stream_0.4.0_arm64.dmg")).toBe(
      "darwin-aarch64",
    );
    expect(resolvePlatformTarget("flat-stream_0.4.0_x64.dmg")).toBe(
      "darwin-x86_64",
    );
    expect(resolvePlatformTarget("flat-stream_0.4.0_x86_64.dmg")).toBe(
      "darwin-x86_64",
    );
    expect(resolvePlatformTarget("flat-stream_0.4.0_amd64.dmg")).toBe(
      "darwin-x86_64",
    );
  });

  it.each([
    "app_aarch64_x64.dmg",
    "app_arm64_x86_64.dmg",
    "app_aarch64_amd64.dmg",
  ])("rejects mixed architecture markers in %s", (name) => {
    expect(resolvePlatformTarget(name)).toBeNull();
  });

  it("rejects unknown artifacts", () => {
    expect(resolvePlatformTarget("latest.json")).toBeNull();
    expect(resolvePlatformTarget("flat-stream_0.4.0.tar.gz")).toBeNull();
    expect(resolvePlatformTarget("flat-stream_0.4.0.dmg")).toBeNull();
  });
});

describe("buildUpdateManifest", () => {
  it("selects the x86_64 installers when higher-priority ARM64 installers are present", () => {
    const files = tempFiles({
      "app_arm64-setup.exe": "windows-arm",
      "app_x64.msi": "windows-x64",
      "app_aarch64.AppImage": "linux-arm",
      "app_amd64.deb": "linux-x64",
    });
    const { manifest } = buildUpdateManifest({
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files,
    });
    expect(manifest.platforms["windows-x86_64"]?.url).toMatch(/\/app_x64\.msi$/);
    expect(manifest.platforms["linux-x86_64"]?.url).toMatch(/\/app_amd64\.deb$/);
  });

  it("rejects duplicate artifact basenames from different directories", () => {
    const files = tempFiles({
      "a/app_x64.msi": "first",
      "b/app_x64.msi": "second",
    });
    expect(() =>
      buildUpdateManifest({
        version: "0.4.0",
        repo: "machaniconico/flat-stream",
        tag: "v0.4.0",
        files,
      }),
    ).toThrow(/Duplicate artifact basename: app_x64\.msi/);
  });

  it("prefers NSIS -setup.exe over MSI", () => {
    const files = tempFiles({
      "Flat Stream_0.4.0_x64-setup.exe": "setup-bytes",
      "Flat Stream_0.4.0_x64_en-US.msi": "msi-bytes",
    });
    const { manifest, sums } = buildUpdateManifest({
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files,
      notes: "Bug fixes",
      pubDate: "2026-12-20T00:00:00Z",
    });
    expect(manifest.version).toBe("0.4.0");
    expect(manifest.notes).toBe("Bug fixes");
    expect(manifest.pub_date).toBe("2026-12-20T00:00:00Z");
    expect(manifest.platforms["windows-x86_64"]).toEqual({
      url: "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/Flat%20Stream_0.4.0_x64-setup.exe",
      sha256: sha256("setup-bytes"),
    });
    expect(sums).toContain(`${sha256("setup-bytes")}  Flat Stream_0.4.0_x64-setup.exe`);
  });

  it("prefers AppImage over deb", () => {
    const files = tempFiles({
      "flat-stream_0.4.0_amd64.AppImage": "appimage-bytes",
      "flat-stream_0.4.0_amd64.deb": "deb-bytes",
    });
    const { manifest } = buildUpdateManifest({
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files,
    });
    expect(manifest.platforms["linux-x86_64"]).toEqual({
      url: "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/flat-stream_0.4.0_amd64.AppImage",
      sha256: sha256("appimage-bytes"),
    });
  });

  it("maps both macOS architectures to separate targets", () => {
    const files = tempFiles({
      "flat-stream_0.4.0_aarch64.dmg": "arm-bytes",
      "flat-stream_0.4.0_x64.dmg": "intel-bytes",
    });
    const { manifest } = buildUpdateManifest({
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files,
    });
    expect(manifest.platforms["darwin-aarch64"]?.sha256).toBe(
      sha256("arm-bytes"),
    );
    expect(manifest.platforms["darwin-x86_64"]?.sha256).toBe(
      sha256("intel-bytes"),
    );
  });

  it("encodes spaces in file names and tags in download URLs", () => {
    const files = tempFiles({
      "Flat Stream 0.4.0 x64-setup.exe": "space-bytes",
    });
    const { manifest } = buildUpdateManifest({
      version: "v0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "release v0.4.0",
      files,
    });
    expect(manifest.platforms["windows-x86_64"]?.url).toBe(
      "https://github.com/machaniconico/flat-stream/releases/download/release%20v0.4.0/Flat%20Stream%200.4.0%20x64-setup.exe",
    );
  });

  it("produces deterministic lowercase SHA-256 digests and sorted sums", () => {
    const files = tempFiles({
      "flat-stream_0.4.0_amd64.deb": "hello",
      "flat-stream_0.4.0_amd64.AppImage": "hello",
    });
    const input = {
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files,
    };
    const first = buildUpdateManifest(input);
    const second = buildUpdateManifest({ ...input, files: [...files].reverse() });
    expect(first.manifest).toEqual(second.manifest);
    expect(first.sums).toBe(second.sums);
    expect(first.manifest.platforms["linux-x86_64"]?.sha256).toBe(
      "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
    );
    expect(first.sums).toBe(
      [
        `${sha256("hello")}  flat-stream_0.4.0_amd64.AppImage`,
        `${sha256("hello")}  flat-stream_0.4.0_amd64.deb`,
        "",
      ].join("\n"),
    );
  });

  it("accepts in-memory file descriptors", () => {
    const { manifest, sums } = buildUpdateManifest({
      version: "0.4.0",
      repo: "machaniconico/flat-stream",
      tag: "v0.4.0",
      files: [{ name: "Flat Stream_0.4.0_x64-setup.exe", content: "memory" }],
    });
    expect(manifest.platforms["windows-x86_64"]?.sha256).toBe(
      sha256("memory"),
    );
    expect(sums).toBe(
      `${sha256("memory")}  Flat Stream_0.4.0_x64-setup.exe\n`,
    );
  });

  it("rejects empty input and unsupported files", () => {
    expect(() =>
      buildUpdateManifest({
        version: "0.4.0",
        repo: "machaniconico/flat-stream",
        tag: "v0.4.0",
        files: [],
      }),
    ).toThrow();
    const files = tempFiles({ "notes.txt": "not an installer" });
    expect(() =>
      buildUpdateManifest({
        version: "0.4.0",
        repo: "machaniconico/flat-stream",
        tag: "v0.4.0",
        files,
      }),
    ).toThrow();
  });

  it("rejects invalid versions", () => {
    const files = tempFiles({
      "Flat Stream_0.4.0_x64-setup.exe": "bytes",
    });
    for (const version of [
      "",
      "latest",
      "1.2",
      "1.2.3.4",
      "01.2.3",
      "1.2.3-",
      "1.2.3 ",
      "V1.2.3",
    ]) {
      expect(() =>
        buildUpdateManifest({
          version,
          repo: "machaniconico/flat-stream",
          tag: "v0.4.0",
          files,
        }),
      ).toThrow();
    }
  });
});

describe("generate-update-manifest CLI", () => {
  it("rejects output paths that collide after Unicode case normalization", () => {
    const cwd = tempDirectory();
    tempFiles({ "app_x64.msi": "installer", "Σ.json": "existing output" }, cwd);
    const result = runManifestCli(
      cwd,
      "--out-manifest",
      "Σ.json",
      "--out-sums",
      "ς.json",
    );
    expect(result.status).toBe(1);
    expect(result.stderr).toMatch(/--out-manifest and --out-sums.*same path/);
    expect(readFileSync(path.join(cwd, "Σ.json"), "utf8")).toBe("existing output");
  });

  it("excludes existing outputs with different casing from checksums", () => {
    const cwd = tempDirectory();
    tempFiles(
      { "app_x64.msi": "installer", "SUMS.txt": "old sums", "LATEST.JSON": "{}" },
      cwd,
    );
    const result = runManifestCli(cwd, "--out-sums", "sums.txt");
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(path.join(cwd, "sums.txt"), "utf8")).toBe(
      `${sha256("installer")}  app_x64.msi\n`,
    );
  });

  it("uses a single v prefix in the default tag for --version v0.4.0", () => {
    const cwd = tempDirectory();
    tempFiles({ "app_x64.msi": "installer" }, cwd);
    const result = runManifestCli(cwd);
    expect(result.status, result.stderr).toBe(0);
    const manifest = JSON.parse(
      readFileSync(path.join(cwd, "latest.json"), "utf8"),
    );
    expect(manifest.platforms["windows-x86_64"].url).toBe(
      "https://github.com/machaniconico/flat-stream/releases/download/v0.4.0/app_x64.msi",
    );
  });

  it("rejects output paths that resolve to the same file before writing", () => {
    const cwd = tempDirectory();
    tempFiles(
      { "app_x64.msi": "installer", "latest.json": "existing output" },
      cwd,
    );
    const output = path.join(cwd, "latest.json");
    const result = runManifestCli(
      cwd,
      "--out-manifest",
      output,
      "--out-sums",
      "./output/../latest.json",
    );
    expect(result.status).toBe(1);
    expect(result.stderr).toMatch(/--out-manifest and --out-sums.*same path/);
    expect(readFileSync(output, "utf8")).toBe("existing output");
  });

  it("rejects output paths that differ only in case before writing", () => {
    const cwd = tempDirectory();
    tempFiles(
      { "app_x64.msi": "installer", "latest.json": "existing output" },
      cwd,
    );
    const result = runManifestCli(
      cwd,
      "--out-manifest",
      "latest.json",
      "--out-sums",
      "LATEST.JSON",
    );
    expect(result.status).toBe(1);
    expect(result.stderr).toMatch(/--out-manifest and --out-sums.*same path/);
    expect(readFileSync(path.join(cwd, "latest.json"), "utf8")).toBe(
      "existing output",
    );
  });
});
