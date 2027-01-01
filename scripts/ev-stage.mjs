import { basename, join } from "node:path";
import {
  constants, copyFileSync, mkdirSync, readFileSync, readdirSync, writeFileSync,
} from "node:fs";
import { readManifest, sha256, snapshot, verifyWindows } from "./verify-ev-signing.mjs";

const { EV_ROOT: root, CARGO_TARGET_DIR: target, FLAT_EV_SIGNER_SHA256: pin } = process.env;
const step = process.argv[2];
let failure = "EV_SIGN_TARGET_INVALID";

function copy(source, dest, hash, replace = false) {
  if (sha256(source) !== hash) throw new Error();
  copyFileSync(source, dest, replace ? 0 : constants.COPYFILE_EXCL);
  if (sha256(dest) !== hash) throw new Error();
}

try {
  const manifest = readManifest();
  const release = join(target, "release");
  const record = root + ".payload";
  const app = join(release, "flat-studio.exe");
  const names = root + ".installers";
  const upload = root + ".upload";
  const checkPayload = files => {
    const hashes = JSON.parse(readFileSync(record, "utf8"));
    if (sha256(app) !== hashes[0] || files.slice(0, 3).some((f, i) => f.hash !== hashes[i])) throw new Error();
  };
  switch (step) {
    case "payload":
      mkdirSync(root);
      for (const dir of ["payload", "review"]) mkdirSync(join(root, dir));
      for (const { path } of manifest.targets.slice(0, 3)) {
        const source = join(release, basename(path));
        copy(source, join(root, path), sha256(source));
      }
      snapshot(root, manifest, undefined, true);
      break;
    case "seal": {
      failure = "EV_SIGN_VERIFY_FAILED";
      const files = await verifyWindows(root, pin, true);
      writeFileSync(record, JSON.stringify(files.map(f => f.hash)), { flag: "wx" });
      copy(files[0].absolute, app, files[0].hash, true);
      break;
    }
    case "installers":
    case "unsigned": {
      const signed = step === "installers";
      if (signed) {
        failure = "EV_SIGN_VERIFY_FAILED";
        checkPayload(snapshot(root, manifest, undefined, true));
        failure = "EV_SIGN_TARGET_INVALID";
        mkdirSync(join(root, "installers"));
      } else mkdirSync(upload);
      const basenames = {};
      for (const { id, path } of manifest.targets.slice(3)) {
        const dir = join(release, "bundle", id);
        const ext = id === "msi" ? ".msi" : ".exe";
        const candidates = readdirSync(dir).filter(name => name.toLowerCase().endsWith(ext));
        if (candidates.length !== 1 || !/_x64(?:[_.-]|$)/i.test(candidates[0])) throw new Error();
        basenames[id] = candidates[0];
        const source = join(dir, candidates[0]);
        copy(source, signed ? join(root, path) : join(upload, candidates[0]), sha256(source));
      }
      if (signed) {
        snapshot(root, manifest);
        writeFileSync(names, JSON.stringify(basenames), { flag: "wx" });
      }
      break;
    }
    case "publish": {
      failure = "EV_SIGN_VERIFY_FAILED";
      const files = await verifyWindows(root, pin);
      checkPayload(files);
      const installers = JSON.parse(readFileSync(names, "utf8"));
      mkdirSync(upload);
      mkdirSync(join(upload, "review"));
      for (const { id, absolute, hash } of files.slice(1)) {
        const dest = id.startsWith("capture-") ? join(upload, "review", basename(absolute))
          : join(upload, basename(installers[id]));
        copy(absolute, dest, hash);
      }
      break;
    }
    default: throw new Error();
  }
} catch (error) {
  process.stdout.write((error.code === "EV_SIGN_TARGET_INVALID" ? error.code : failure) + "\n");
  process.exitCode = 1;
}
