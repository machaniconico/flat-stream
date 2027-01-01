import { appendFileSync } from "node:fs";
import { decideSigningMode, validPin } from "./verify-ev-signing.mjs";

const env = process.env;
const eligible = env.ELIGIBLE === "true";
const enforced = env.FLAT_EV_SIGNING_ENFORCED ?? "";
const credentialsPresent = [env.SM_API_KEY, env.SM_CLIENT_CERT_FILE_B64, env.SM_CLIENT_CERT_PASSWORD]
  .map(value => Boolean(value?.trim()));

function validHost(value) {
  if (!/^https:\/\/[a-zA-Z0-9.-]+\/?$/.test(value)) return false;
  const url = URL.parse(value);
  return url && !url.username && !url.password && !url.search && !url.hash &&
    url.hostname.endsWith(".digicert.com");
}

try {
  if (eligible && enforced !== "" && enforced !== "true") throw new Error();
  const mode = decideSigningMode({
    eligible, credentialsPresent,
    requireEvSigning: env.REQUESTED === "true" || (eligible && enforced === "true"),
    configValid: Boolean(validHost(env.SM_HOST)) &&
      /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(env.SM_KEYPAIR_ALIAS ?? "") &&
      validPin(env.FLAT_EV_SIGNER_SHA256),
  });
  appendFileSync(env.GITHUB_OUTPUT, `mode=${mode}\n`);
  if (mode === "unsigned") process.stdout.write("EV_SIGN_SKIPPED\n");
} catch (error) {
  process.stdout.write(error.code === "EV_SIGN_CONTEXT_DENIED"
    ? "EV_SIGN_CONTEXT_DENIED\n" : "EV_SIGN_CONFIG_INVALID\n");
  process.exitCode = 1;
}
