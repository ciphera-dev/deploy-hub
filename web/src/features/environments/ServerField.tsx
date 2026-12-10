import { useQuery } from "@tanstack/react-query";
import { useId, type CSSProperties } from "react";

import { Select } from "@/design-system";
import { fetchServers, type Server } from "@/features/servers/api";
import { ApiError } from "@/lib/api/errors";

// Choix du serveur d'un environnement (nouvel environnement, nouveau projet) :
// seuls les serveurs en ligne et non drainés sont proposés ; les autres restent
// visibles, grisés, avec leur raison, dans la liste et dans la description du
// champ (lue par un lecteur d'écran sans ouvrir la liste).

const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-muted)" };
const note: CSSProperties = { margin: 0, padding: 0, listStyle: "none", display: "flex", flexDirection: "column", gap: 4, font: "400 11px/1.4 var(--font-sans)", color: "var(--text-faint)" };

/** Raison pour laquelle un serveur ne peut pas recevoir un nouvel environnement (`null` : il le peut). */
export function serverUnavailable(s: Pick<Server, "status" | "online" | "draining">): string | null {
  if (s.status === "revoked") return "révoqué";
  if (s.draining) return "en drainage, ne reçoit plus de nouvel environnement";
  if (!s.online) return "hors ligne";
  return null;
}

/** Premier serveur qui peut recevoir un environnement (le serveur local d'abord, ordre de l'API). */
export function defaultServer(servers: Server[] | null | undefined): string {
  return servers?.find((s) => !serverUnavailable(s))?.id ?? "";
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/**
 * Serveurs non révoqués (GET /api/servers, lecture des serveurs : tous les rôles). Une lecture
 * en échec (hors session expirée) donne `null` : le champ est masqué et le serveur choisit
 * (serveur local), sans écran d'erreur à la place de la fenêtre.
 */
export function useServerChoices() {
  return useQuery({
    queryKey: ["servers", "choices"] as const,
    queryFn: async ({ signal }) => {
      try {
        return (await fetchServers(signal)).servers;
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) throw e;
        return null;
      }
    },
    staleTime: 30_000,
  });
}

export function ServerField({ servers, value, onChange, style }: { servers: Server[]; value: string; onChange: (id: string) => void; style?: CSSProperties }) {
  const id = useId();
  const unavailable = servers.map((s) => [s, serverUnavailable(s)] as const).filter((x): x is readonly [Server, string] => x[1] !== null);
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8, minWidth: 0, ...style }}>
      <span id={id + "-label"} style={lbl}>
        Serveur
      </span>
      <Select
        ariaLabel="Serveur"
        ariaLabelledBy={id + "-label"}
        ariaDescribedBy={unavailable.length ? id + "-note" : undefined}
        mono
        placeholder="Choisir un serveur"
        items={servers.map((s) => {
          const reason = serverUnavailable(s);
          return { value: s.id, label: s.name, hint: reason ? capital(reason) : (s.public_ipv4 ?? s.public_ipv6 ?? undefined), disabled: reason !== null };
        })}
        value={value}
        onChange={onChange}
        style={{ width: "100%", height: 36 }}
      />
      {unavailable.length === servers.length && (
        <span role="alert" style={{ ...note, color: "var(--text-body)" }}>
          Aucun serveur disponible : attendez qu'un serveur soit en ligne, ou ajoutez-en un depuis la page Serveurs.
        </span>
      )}
      {unavailable.length > 0 && (
        <ul id={id + "-note"} style={note}>
          {unavailable.map(([s, reason]) => (
            <li key={s.id}>
              <span style={{ fontFamily: "var(--font-mono)" }}>{s.name}</span> : {reason}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
