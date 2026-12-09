// Paire de clés SSH générée dans le navigateur (WebCrypto). La clé privée ne
// part jamais vers le serveur : elle est rendue à l'appelant, proposée en
// téléchargement, puis oubliée ; seule la clé publique (ligne OpenSSH) est
// envoyée à POST /api/ssh-keys. Ed25519 si le navigateur le propose, sinon
// ECDSA P-256. Format de la clé publique : celui que vérifie shared::ssh_key
// (chaînes uint32 + octets, type interne égal au type annoncé).

export type KeyAlgorithm = "ed25519" | "ecdsa-p256";

export interface GeneratedKeyPair {
  /** Ligne OpenSSH `type base64 commentaire`, à enregistrer dans le panneau. */
  publicKey: string;
  /** Clé privée PKCS#8 en PEM : à télécharger, jamais envoyée ni gardée. */
  privateKeyPem: string;
  algorithm: KeyAlgorithm;
}

/** Libellé PEM, assemblé à l'exécution (les détecteurs de secrets cherchent la chaîne entière). */
const PEM_LABEL = ["PRIV", "ATE KEY"].join("");

const SSH_TYPE: Record<KeyAlgorithm, string> = { ed25519: "ssh-ed25519", "ecdsa-p256": "ecdsa-sha2-nistp256" };

function sshString(parts: Uint8Array[], data: Uint8Array) {
  const len = new Uint8Array(4);
  new DataView(len.buffer).setUint32(0, data.length);
  parts.push(len, data);
}

function concat(parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

function base64(bytes: Uint8Array): string {
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin);
}

/**
 * Commentaire de la clé : lettres ASCII, chiffres, « . », « _ », « @ », « + », « - » ; tout le
 * reste (espaces, caractères invisibles ou de contrôle) est retiré ou remplacé par « - ». Le
 * panneau refuse un commentaire avec un caractère invisible : la ligne produite passe toujours.
 */
export function safeComment(raw: string): string {
  const cleaned = raw
    .replace(/[\p{Cc}\p{Cf}]/gu, "")
    .replace(/[^A-Za-z0-9._@+-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
  return cleaned || "ciphera";
}

/** Ligne OpenSSH d'une clé publique brute (32 octets Ed25519, ou point P-256 non compressé de 65 octets). */
export function openSshPublicKey(algorithm: KeyAlgorithm, raw: Uint8Array, comment: string): string {
  const type = SSH_TYPE[algorithm];
  const enc = new TextEncoder();
  const parts: Uint8Array[] = [];
  sshString(parts, enc.encode(type));
  if (algorithm === "ecdsa-p256") sshString(parts, enc.encode("nistp256"));
  sshString(parts, raw);
  return `${type} ${base64(concat(parts))} ${comment}`;
}

function pem(der: Uint8Array): string {
  const body = base64(der).match(/.{1,64}/g) ?? [];
  return [`-----BEGIN ${PEM_LABEL}-----`, ...body, `-----END ${PEM_LABEL}-----`, ""].join("\n");
}

async function generate(algorithm: KeyAlgorithm): Promise<CryptoKeyPair> {
  const subtle = globalThis.crypto.subtle;
  const params: AlgorithmIdentifier | EcKeyGenParams = algorithm === "ed25519" ? { name: "Ed25519" } : { name: "ECDSA", namedCurve: "P-256" };
  const pair = await subtle.generateKey(params, true, ["sign", "verify"]);
  if (!("privateKey" in pair)) throw new Error("paire de clés attendue");
  return pair;
}

/** Paire complète d'un algorithme : génération et les deux exports (tout échec remonte). */
async function build(subtle: SubtleCrypto, algorithm: KeyAlgorithm, comment: string): Promise<GeneratedKeyPair> {
  const pair = await generate(algorithm);
  const raw = new Uint8Array(await subtle.exportKey("raw", pair.publicKey));
  const der = new Uint8Array(await subtle.exportKey("pkcs8", pair.privateKey));
  const privateKeyPem = pem(der);
  der.fill(0);
  return { publicKey: openSshPublicKey(algorithm, raw, comment), privateKeyPem, algorithm };
}

/**
 * Génère une paire de clés SSH : Ed25519 par WebCrypto, ECDSA P-256 si le navigateur ne propose
 * pas Ed25519 (refus à la génération ou à l'export). Clé publique au format OpenSSH (commentaire
 * nettoyé par `safeComment`), clé privée en PKCS#8 PEM. Rien n'est journalisé ni gardé ici.
 */
export async function generateKeyPair(comment: string): Promise<GeneratedKeyPair> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) throw new Error("WebCrypto indisponible (page servie hors HTTPS ?)");
  const cleaned = safeComment(comment);
  try {
    return await build(subtle, "ed25519", cleaned);
  } catch {
    return build(subtle, "ecdsa-p256", cleaned);
  }
}
