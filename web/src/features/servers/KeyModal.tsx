import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { Button, Icon, Modal, TextField } from "@/design-system";
import { FormError } from "@/features/auth/ui";

import { addSshKey, SSH_KEYS_QUERY_KEY } from "./api";
import { generateKeyPair, safeComment, type GeneratedKeyPair } from "./sshKeygen";

// ServerManage.jsx#SshView (« Importer une clé publique », « Générer une
// nouvelle paire ») branché sur POST /api/ssh-keys, qui ne reçoit que la clé
// publique. La paire générée ne quitte jamais le navigateur : la clé privée est
// gardée dans une référence (jamais dans l'état rendu, ni le stockage, ni une
// requête). Elle reste téléchargeable (un clic ne prouve pas que le fichier
// est enregistré : boîte annulée, téléchargement bloqué) jusqu'à
// l'enregistrement de la clé publique, qui demande une confirmation explicite ;
// elle est oubliée à l'enregistrement et à la fermeture de la fenêtre.

type Mode = "import" | "generate";

/** Libellé PEM, assemblé à l'exécution. */
const PRIVATE_LABEL = ["PRIV", "ATE KEY"].join("");

/** Clé privée collée à la place de la clé publique (même idée que le panneau : refus sans envoi). */
const looksPrivate = (text: string) => text.includes("-----BEGIN") || text.includes(PRIVATE_LABEL);

/** Types admis par shared::ssh_key. */
const KEY_TYPE = /^(ssh-ed25519|ecdsa-sha2-nistp(256|384|521)|ssh-rsa) /;

/** Délai avant de libérer l'URL du fichier (laisse le navigateur lancer le téléchargement). */
const REVOKE_AFTER_MS = 1_000;

function download(name: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type: "application/x-pem-file" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.rel = "noopener";
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), REVOKE_AFTER_MS);
}

export function KeyModal({ onClose, onAdded }: { onClose: () => void; onAdded: (name: string) => void }) {
  const client = useQueryClient();
  const [mode, setMode] = useState<Mode>("import");
  const [name, setName] = useState("");
  const [publicKey, setPublicKey] = useState("");
  const [generated, setGenerated] = useState<Omit<GeneratedKeyPair, "privateKeyPem"> | null>(null);
  const [downloaded, setDownloaded] = useState(false);
  const [kept, setKept] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const privateRef = useRef<string | null>(null);
  const formId = useId();
  const formRef = useRef<HTMLFormElement>(null);

  // Clé privée oubliée à la fermeture, quoi qu'il arrive.
  useEffect(
    () => () => {
      privateRef.current = null;
    },
    [],
  );
  useEffect(() => {
    const timer = setTimeout(() => formRef.current?.querySelector<HTMLElement>("input[type='text'], input:not([type])")?.focus(), 0);
    return () => clearTimeout(timer);
  }, []);

  const pasted = publicKey.trim();
  const privatePasted = mode === "import" && looksPrivate(publicKey);
  const shapeProblem = mode === "import" && pasted && !privatePasted && (!KEY_TYPE.test(pasted) || /[\r\n]/.test(pasted)) ? "Collez une seule ligne qui commence par ssh-ed25519, ecdsa-sha2-… ou ssh-rsa (fichier .pub)." : "";
  const canSave = !!name.trim() && !busy && (mode === "import" ? !!pasted && !privatePasted && !shapeProblem : !!generated && downloaded && kept);

  const switchMode = (next: Mode) => {
    setMode(next);
    setErr("");
  };

  const generate = async () => {
    setBusy(true);
    setErr("");
    try {
      const pair = await generateKeyPair(name.trim());
      privateRef.current = pair.privateKeyPem;
      setGenerated({ publicKey: pair.publicKey, algorithm: pair.algorithm });
      setDownloaded(false);
      setKept(false);
    } catch {
      setErr("Ce navigateur ne sait pas générer de clé (WebCrypto indisponible). Importez une clé créée avec ssh-keygen.");
    } finally {
      setBusy(false);
    }
  };

  const savePrivate = () => {
    const pem = privateRef.current;
    if (!pem || !generated) return;
    download(`ciphera-${safeComment(name.trim())}.pem`, pem);
    setDownloaded(true);
  };

  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (!canSave) return;
    setBusy(true);
    const line = mode === "import" ? pasted : generated!.publicKey;
    const result = await addSshKey(name.trim(), line);
    setBusy(false);
    if (!result.ok) return setErr(result.message);
    privateRef.current = null;
    void client.invalidateQueries({ queryKey: SSH_KEYS_QUERY_KEY });
    onAdded(result.data.name);
  };

  return (
    <Modal
      title="Ajouter une clé SSH"
      description="Clé de secours de l'administrateur, déposée dans /root/.ssh/authorized_keys des serveurs choisis. Ciphera ne se connecte jamais en SSH."
      width={560}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" type="submit" form={formId} icon={busy && mode === "import" ? "Loader" : "Plus"} disabled={!canSave}>
            {mode === "import" ? "Ajouter la clé" : "Enregistrer la clé publique"}
          </Button>
        </>
      }
    >
      <form id={formId} ref={formRef} onSubmit={(e) => void save(e)} className="srv-form">
        <fieldset className="srv-choice">
          <legend className="srv-label">Origine de la clé</legend>
          <label className="srv-choice__item">
            <input type="radio" name={`${formId}-mode`} checked={mode === "import"} onChange={() => switchMode("import")} />
            <span>Importer une clé publique</span>
          </label>
          <label className="srv-choice__item">
            <input type="radio" name={`${formId}-mode`} checked={mode === "generate"} onChange={() => switchMode("generate")} />
            <span>Générer une paire dans le navigateur</span>
          </label>
        </fieldset>
        <TextField label="Nom de la clé" placeholder="Portable de Lina" autoComplete="off" value={name} onChange={(v) => { setName(v); setErr(""); }} hint="64 caractères au plus." />
        {mode === "import" ? (
          <label className="srv-stack">
            <span className="srv-label">Clé publique</span>
            <textarea
              className="srv-textarea"
              rows={4}
              spellCheck={false}
              autoComplete="off"
              placeholder="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA… vous@poste"
              value={publicKey}
              onChange={(e) => { setPublicKey(e.target.value); setErr(""); }}
            />
          </label>
        ) : (
          <div className="srv-stack srv-stack--gap">
            <p className="srv-text">La paire est créée dans ce navigateur. La clé privée n'est jamais envoyée au panneau : téléchargez-la ; elle est oubliée à la fermeture de cette fenêtre.</p>
            {!generated ? (
              <Button icon={busy ? "Loader" : "Sparkles"} disabled={!name.trim() || busy} onClick={() => void generate()}>
                Générer la paire
              </Button>
            ) : (
              <>
                <span className="srv-label">Clé publique ({generated.algorithm === "ed25519" ? "Ed25519" : "ECDSA P-256, Ed25519 indisponible dans ce navigateur"})</span>
                <span className="srv-mono srv-keyline" data-testid="generated-public-key">
                  {generated.publicKey}
                </span>
                <Button icon="Download" onClick={savePrivate}>
                  {downloaded ? "Télécharger à nouveau la clé privée" : "Télécharger la clé privée"}
                </Button>
                {downloaded && (
                  <label className="srv-choice__item">
                    <input type="checkbox" className="srv-check" checked={kept} onChange={(e) => setKept(e.target.checked)} />
                    <span>J'ai bien enregistré la clé privée</span>
                  </label>
                )}
                <p className="srv-sub">
                  Sur votre poste : <span className="srv-mono">chmod 600</span> sur le fichier, puis <span className="srv-mono">ssh -i &lt;fichier&gt; root@&lt;adresse&gt;</span> une fois la clé déposée sur un serveur.
                </p>
              </>
            )}
          </div>
        )}
        {privatePasted && (
          <p role="alert" className="srv-alert srv-alert--inline">
            <Icon name="ShieldX" size={14} color="var(--text-negative)" />
            Ceci est une clé privée : elle ne doit jamais quitter votre poste. Collez la clé publique (fichier .pub).
          </p>
        )}
        {shapeProblem && <FormError>{shapeProblem}</FormError>}
        {err && <FormError>{err}</FormError>}
      </form>
    </Modal>
  );
}
