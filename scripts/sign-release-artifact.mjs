#!/usr/bin/env node

// Signs one or more Lumia release installer artifacts with the official
// Ed25519 key, writing a detached `<artifact>.sig` file containing the
// base64-encoded signature over the exact artifact bytes (matching
// `crates/lumia-app/src/update_check.rs`).

import { createPrivateKey, createPublicKey, sign, verify } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

import { OFFICIAL_PUBLIC_KEY_HEX } from "./sign-plugin-package.mjs";

function privateKeyFrom(value) {
  if (value.includes("-----BEGIN")) {
    return createPrivateKey(value.replaceAll("\\n", "\n"));
  }
  return createPrivateKey({
    key: Buffer.from(value, "base64"),
    format: "der",
    type: "pkcs8",
  });
}

async function main() {
  const artifacts = process.argv.slice(2).filter((arg) => arg.length > 0);
  if (artifacts.length === 0) {
    throw new Error("usage: node scripts/sign-release-artifact.mjs <artifact> [...]");
  }

  const keyValue = process.env.LUMIA_PLUGIN_SIGNING_KEY_PEM;
  if (!keyValue) {
    throw new Error("LUMIA_PLUGIN_SIGNING_KEY_PEM is not configured");
  }

  const privateKey = privateKeyFrom(keyValue);
  const publicKey = createPublicKey(privateKey);
  const publicDer = publicKey.export({ format: "der", type: "spki" });
  const rawPublicKey = publicDer.subarray(publicDer.length - 32);
  const expectedPublicKey = Buffer.from(
    process.env.LUMIA_EXPECTED_PUBLIC_KEY_HEX ?? OFFICIAL_PUBLIC_KEY_HEX,
    "hex",
  );
  if (!rawPublicKey.equals(expectedPublicKey)) {
    throw new Error("signing key does not match Lumia's official public key");
  }

  for (const artifact of artifacts) {
    const resolved = path.resolve(artifact);
    const bytes = await readFile(resolved);
    const signature = sign(null, bytes, privateKey);
    if (!verify(null, bytes, publicKey, signature)) {
      throw new Error(`self-verification failed for ${resolved}`);
    }
    const sigPath = `${resolved}.sig`;
    await writeFile(sigPath, `${signature.toString("base64")}\n`, "utf8");
    process.stdout.write(`Signed ${path.basename(resolved)} -> ${path.basename(sigPath)}\n`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error) => {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  });
}
