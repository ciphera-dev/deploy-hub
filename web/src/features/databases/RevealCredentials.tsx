import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";

import { IconButton, useToast } from "@/design-system";
import { StepUpModal } from "@/features/settings/StepUpModal";
import { copyText } from "@/lib/clipboard";

import { databaseName, REVEAL_MS, SCHEMES, useRevealCredentials, type DatabaseCredentials, type DatabaseView } from "./api";

// Carte Connexion de Databases.jsx#Detail : onglets URI, CLI et .env. Le mot de passe reste
// masqué tant que « Afficher » n'est pas passé par la confirmation renforcée
// (POST /api/databases/{id}/credentials, D13). Une fois révélé, le clair vit seulement dans
// l'état de ce composant : jamais dans le cache de react-query, le stockage du navigateur ni
// l'URL. Il est effacé au repli du détail (démontage), après 60 s, et dès qu'une opération
// (rotation) commence, car il serait alors périmé (D15).

export const MASK = "••••••••";
const TABS = ["URI", "CLI", ".env"] as const;
type Tab = (typeof TABS)[number];
/** Segment coloré : s schéma, u compte, p mot de passe, h hôte, n port, d base, m ponctuation. */
type Part = [string, "s" | "u" | "p" | "h" | "n" | "d" | "m"];

/** URI de connexion, segment par segment (`shared::databases::connection_url`). */
function uriParts(d: DatabaseView, user: string, password: string, host: string, db: string): Part[] {
  const base: Part[] = [[`${SCHEMES[d.engine] ?? d.engine}://`, "s"], [user, "u"], [":", "m"], [password, "p"], ["@", "m"], [host, "h"], [":", "m"], [String(d.port), "n"], ["/", "m"], [db, "d"]];
  return d.engine === "mongodb" ? [...base, ["?authSource=", "m"], [user, "u"]] : base;
}

/** Commande du client du moteur : le mot de passe n'y figure jamais (il est demandé par le client). */
function cliParts(d: DatabaseView, user: string, host: string, db: string): Part[] {
  const port = String(d.port);
  switch (d.engine) {
    case "postgresql":
      return [["psql ", "s"], ["-h ", "m"], [host, "h"], [" -p ", "m"], [port, "n"], [" -U ", "m"], [user, "u"], [" -d ", "m"], [db, "d"]];
    case "mongodb":
      return [["mongosh ", "s"], ["--host ", "m"], [host, "h"], [" --port ", "m"], [port, "n"], [" -u ", "m"], [user, "u"], [" --authenticationDatabase ", "m"], [user, "u"], [" ", "m"], [db, "d"]];
    case "redis":
      return [["redis-cli ", "s"], ["-h ", "m"], [host, "h"], [" -p ", "m"], [port, "n"], [" --user ", "m"], [user, "u"], [" --askpass -n ", "m"], [db, "d"]];
    default:
      return [["mysql ", "s"], ["-h ", "m"], [host, "h"], [" -P ", "m"], [port, "n"], [" -u ", "m"], [user, "u"], [" -p ", "m"], [db, "d"]];
  }
}

export function RevealCredentials({ database: d, variable, canReveal, blocked }: { database: DatabaseView; variable: string; canReveal: boolean; blocked: string | null }) {
  const { flash } = useToast();
  const reveal = useRevealCredentials(d.id);
  const [tab, setTab] = useState<Tab>("URI");
  const [asking, setAsking] = useState(false);
  const [revealed, setRevealed] = useState<DatabaseCredentials | null>(null);
  // Demande de révélation en cours : remise à zéro quand la fenêtre se ferme (Annuler, Échap) ou
  // au démontage ; une réponse arrivée ensuite est ignorée, jamais affichée.
  const requested = useRef(false);
  useEffect(() => () => void (requested.current = false), []);
  const ids = useId();
  const tabId = (t: Tab) => `${ids}-tab-${TABS.indexOf(t)}`;
  const panelId = `${ids}-panel`;
  const onTabKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    const i = TABS.indexOf(tab);
    const next = e.key === "ArrowRight" ? (i + 1) % TABS.length : e.key === "ArrowLeft" ? (i + TABS.length - 1) % TABS.length : e.key === "Home" ? 0 : e.key === "End" ? TABS.length - 1 : -1;
    if (next < 0) return;
    e.preventDefault();
    setTab(TABS[next]!);
    document.getElementById(tabId(TABS[next]!))?.focus();
  };

  // Effacé après 60 s.
  useEffect(() => {
    if (!revealed) return;
    const timer = setTimeout(() => setRevealed(null), REVEAL_MS);
    return () => clearTimeout(timer);
  }, [revealed]);
  // Effacé dès qu'une opération attend : après une rotation, il serait périmé (mise à jour
  // pendant le rendu, sans effet ni rendu intermédiaire qui l'afficherait).
  const pending = !!d.pending_op;
  if (pending && revealed !== null) setRevealed(null);

  const shown = revealed !== null && !pending;
  const user = shown ? revealed.user : d.user;
  const host = shown ? revealed.host : d.host;
  const db = shown ? revealed.database : databaseName(d);
  const password = shown ? revealed.password : MASK;
  const uri = uriParts(d, user, password, host, db);
  const parts: Part[] = tab === "URI" ? uri : tab === "CLI" ? cliParts(d, user, host, db) : [[variable, "u"], ["=", "m"], ...uri.map(([t]) => [t, "h"] as Part)];
  const withPassword = tab !== "CLI";

  const copy = async () => {
    let text = parts.map(([t]) => t).join("");
    if (shown && tab === "URI") text = revealed.url;
    if (shown && tab === ".env") text = `${variable}=${revealed.url}`;
    const ok = await copyText(text);
    if (!ok) return flash("Copie impossible : sélectionnez le texte à la main.");
    flash(withPassword && !shown ? "Copié sans le mot de passe : révélez d'abord le mot de passe." : "Copié dans le presse-papiers.");
  };

  return (
    <>
      <div className="db-code">
        <div className="db-code__bar" role="tablist" aria-label="Format de connexion">
          {TABS.map((t) => (
            <button key={t} id={tabId(t)} type="button" role="tab" className="db-tab" aria-selected={tab === t} aria-controls={panelId} tabIndex={tab === t ? 0 : -1} onClick={() => setTab(t)} onKeyDown={onTabKey}>
              {t}
            </button>
          ))}
          <span className="db-spacer" />
          {canReveal && (
            <IconButton
              size={26}
              variant="ghost"
              icon={shown ? "EyeOff" : "Eye"}
              label={shown ? "Masquer le mot de passe" : "Afficher le mot de passe"}
              disabled={!shown && !!blocked}
              title={!shown && blocked ? blocked : undefined}
              onClick={() => {
                if (shown) return setRevealed(null);
                requested.current = true;
                setAsking(true);
              }}
            />
          )}
          <IconButton size={26} variant="ghost" icon="Copy" label="Copier" onClick={() => void copy()} />
        </div>
        <p className="db-code__text" data-testid="connection-text" role="tabpanel" id={panelId} aria-labelledby={tabId(tab)} tabIndex={0}>
          {parts.map(([t, k], i) => (
            <span key={i} data-k={k}>
              {t}
            </span>
          ))}
        </p>
      </div>
      {shown && revealed.replicas.length > 0 && tab === "URI" && (
        <ul className="db-reasons" aria-label="Réplicas en lecture">
          {revealed.replicas.map((r) => (
            <li key={r.index} className="db-mono">
              Réplica {r.index} : {r.url}
            </li>
          ))}
        </ul>
      )}
      <p className="db-hint db-live" role="status">
        {shown ? "Mot de passe affiché pendant 60 secondes au plus, puis masqué de nouveau." : ""}
      </p>
      {asking && (
        <StepUpModal<DatabaseCredentials>
          title={`Afficher le mot de passe de ${d.name} ?`}
          description="Confirmez votre identité. Le mot de passe reste affiché 60 secondes au plus ; l'affichage est noté dans le journal d'audit."
          action="Afficher"
          icon="Eye"
          run={reveal}
          onClose={() => {
            requested.current = false;
            setAsking(false);
          }}
          onDone={(creds) => {
            setAsking(false);
            if (!requested.current) return;
            requested.current = false;
            setRevealed(creds);
          }}
        />
      )}
    </>
  );
}
