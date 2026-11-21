// Test-only key provisioning. Never invoke the user's Keychain or reuse their vault key.
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
export function credentialFixture(root) {
  const key = path.join(root, "fixture-credential-master.key");
  if (!fs.existsSync(key))
    fs.writeFileSync(key, crypto.randomBytes(32), { mode: 0o600 });
  return { KAGEHA_CREDENTIAL_KEY_FILE: key };
}
