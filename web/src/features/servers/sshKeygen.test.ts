import { afterEach, expect, it, vi } from "vitest";

import { generateKeyPair, openSshPublicKey, safeComment } from "./sshKeygen";

// Même règle que shared::ssh_key (crates/shared/src/ssh_key.rs), réécrite ici pour vérifier la
// sortie du navigateur : une ligne « type base64 commentaire », chaînes uint32 + octets, type
// interne égal au type annoncé, 32 octets pour ed25519, courbe nistp256 et point non compressé de
// 65 octets pour ECDSA, aucun octet en trop, aucun caractère de contrôle, 1024 octets au plus.

function strings(blob: Uint8Array): Uint8Array[] {
  const out: Uint8Array[] = [];
  let at = 0;
  while (at < blob.length) {
    if (at + 4 > blob.length) throw new Error("contenu tronqué");
    const len = new DataView(blob.buffer, blob.byteOffset + at, 4).getUint32(0);
    at += 4;
    if (at + len > blob.length) throw new Error("contenu tronqué");
    out.push(blob.subarray(at, at + len));
    at += len;
  }
  return out;
}

/** Caractère refusé par shared::ssh_key::forbidden_char. */
function forbidden(c: string): boolean {
  const n = c.codePointAt(0)!;
  return n < 0x20 || (n >= 0x7f && n <= 0x9f) || (n >= 0x200b && n <= 0x200f) || (n >= 0x2028 && n <= 0x202e) || (n >= 0x2060 && n <= 0x206f) || n === 0xfeff;
}

const text = (b: Uint8Array) => new TextDecoder().decode(b);
const fromB64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

function checkLine(line: string, comment: string): string {
  expect(new TextEncoder().encode(line).length).toBeLessThanOrEqual(1024);
  expect([...line].some(forbidden)).toBe(false);
  const [kind, b64, ...rest] = line.split(" ");
  expect(rest.join(" ")).toBe(comment);
  expect(b64).toMatch(/^[A-Za-z0-9+/]+={0,2}$/);
  const parts = strings(fromB64(b64!));
  expect(text(parts[0]!)).toBe(kind);
  if (kind === "ssh-ed25519") {
    expect(parts).toHaveLength(2);
    expect(parts[1]!.length).toBe(32);
  } else {
    expect(kind).toBe("ecdsa-sha2-nistp256");
    expect(parts).toHaveLength(3);
    expect(text(parts[1]!)).toBe("nistp256");
    expect(parts[2]!.length).toBe(65);
    expect(parts[2]![0]).toBe(4);
  }
  return kind!;
}

// En-tête construit à l'exécution : jamais écrit tel quel dans le source (détecteurs de secrets).
const PEM_LABEL = ["PRIV", "ATE KEY"].join("");

function checkPem(pem: string) {
  const lines = pem.trim().split("\n");
  expect(lines[0]).toBe(`-----BEGIN ${PEM_LABEL}-----`);
  expect(lines.at(-1)).toBe(`-----END ${PEM_LABEL}-----`);
  for (const l of lines.slice(1, -1)) expect(l).toMatch(/^[A-Za-z0-9+/=]{1,64}$/);
}

afterEach(() => vi.restoreAllMocks());

it("la clé publique générée est une ligne OpenSSH valide", async () => {
  const pair = await generateKeyPair("admin@poste");
  expect(["ed25519", "ecdsa-p256"]).toContain(pair.algorithm);
  const kind = checkLine(pair.publicKey, "admin@poste");
  expect(kind).toBe(pair.algorithm === "ed25519" ? "ssh-ed25519" : "ecdsa-sha2-nistp256");
  checkPem(pair.privateKeyPem);
  // La clé publique ne contient rien de la clé privée.
  expect(pair.publicKey).not.toContain(pair.privateKeyPem.split("\n")[1]!.slice(0, 24));
});

it("même encodage que la clé de test d'OpenSSH (shared::ssh_key)", () => {
  // Vecteur des tests Rust (fingerprint_is_the_one_of_ssh_keygen).
  const line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJclbTCnKO8yne7X/IAvxZfZY8VBKVX5kEGgLFTDuKyS admin@poste";
  const raw = strings(fromB64(line.split(" ")[1]!))[1]!;
  expect(openSshPublicKey("ed25519", raw, "admin@poste")).toBe(line);
});

it("sans Ed25519 dans le navigateur : ECDSA P-256", async () => {
  withoutEd25519();
  const pair = await generateKeyPair("ci");
  expect(pair.algorithm).toBe("ecdsa-p256");
  checkLine(pair.publicKey, "ci");
  checkPem(pair.privateKeyPem);
});

/** Force le repli P-256 : Ed25519 refusé à la génération. */
function withoutEd25519() {
  const subtle = globalThis.crypto.subtle;
  const original = subtle.generateKey.bind(subtle);
  vi.spyOn(subtle, "generateKey").mockImplementation(((alg: AlgorithmIdentifier, extractable: boolean, usages: KeyUsage[]) => {
    const name = typeof alg === "string" ? alg : alg.name;
    if (name === "Ed25519") return Promise.reject(new DOMException("Algorithm: Unrecognized name", "NotSupportedError"));
    return original(alg as EcKeyGenParams, extractable, usages);
  }) as typeof subtle.generateKey);
}

/** Signe avec la clé privée PEM, vérifie avec la clé publique décodée de la ligne OpenSSH. */
async function signsWith(privateKeyPem: string, publicLine: string, message: Uint8Array<ArrayBuffer>): Promise<boolean> {
  const subtle = globalThis.crypto.subtle;
  const der = fromB64(privateKeyPem.trim().split(/\n/).slice(1, -1).join(""));
  const parts = strings(fromB64(publicLine.split(" ")[1]!));
  const ed = text(parts[0]!) === "ssh-ed25519";
  const keyAlg: AlgorithmIdentifier | EcKeyImportParams = ed ? { name: "Ed25519" } : { name: "ECDSA", namedCurve: "P-256" };
  const signAlg: AlgorithmIdentifier | EcdsaParams = ed ? { name: "Ed25519" } : { name: "ECDSA", hash: "SHA-256" };
  const priv = await subtle.importKey("pkcs8", der, keyAlg, false, ["sign"]);
  const pub = await subtle.importKey("raw", parts.at(-1)!.slice(), keyAlg, false, ["verify"]);
  const signature = await subtle.sign(signAlg, priv, message);
  return subtle.verify(signAlg, pub, signature, message);
}

const MESSAGE = new TextEncoder().encode("ciphera : aller-retour de signature");

it("la clé privée signe ce que vérifie la clé publique (Ed25519)", async () => {
  const pair = await generateKeyPair("a");
  expect(pair.algorithm).toBe("ed25519");
  expect(await signsWith(pair.privateKeyPem, pair.publicKey, MESSAGE)).toBe(true);
  // Contre-épreuve : la clé publique d'une autre paire refuse la signature.
  const other = await generateKeyPair("b");
  expect(await signsWith(pair.privateKeyPem, other.publicKey, MESSAGE)).toBe(false);
});

it("la clé privée signe ce que vérifie la clé publique (ECDSA P-256)", async () => {
  withoutEd25519();
  const pair = await generateKeyPair("a");
  expect(pair.algorithm).toBe("ecdsa-p256");
  expect(await signsWith(pair.privateKeyPem, pair.publicKey, MESSAGE)).toBe(true);
  const other = await generateKeyPair("b");
  expect(await signsWith(pair.privateKeyPem, other.publicKey, MESSAGE)).toBe(false);
});

it("Ed25519 généré mais non exportable : repli P-256", async () => {
  const subtle = globalThis.crypto.subtle;
  const original = subtle.exportKey.bind(subtle);
  vi.spyOn(subtle, "exportKey").mockImplementation(((format: KeyFormat, key: CryptoKey) => {
    if (key.algorithm.name === "Ed25519" && format === "raw") return Promise.reject(new DOMException("export refusé", "NotSupportedError"));
    return original(format as "raw", key);
  }) as typeof subtle.exportKey);
  const pair = await generateKeyPair("ci");
  expect(pair.algorithm).toBe("ecdsa-p256");
  checkLine(pair.publicKey, "ci");
  checkPem(pair.privateKeyPem);
});

it("commentaire réduit aux caractères sûrs", () => {
  expect(safeComment("Lina — laptop\n")).toBe("Lina-laptop");
  expect(safeComment(`a${String.fromCodePoint(0x202e)}b c`)).toBe("ab-c");
  expect(safeComment("x".repeat(200))).toHaveLength(64);
  expect(safeComment("   ")).toBe("ciphera");
});
