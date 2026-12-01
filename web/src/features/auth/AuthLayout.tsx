import type { ReactNode } from "react";

import { CipheraLogo, Icon } from "@/design-system";

import "./login.css";

/** Etape du panneau de gauche : numero, titre, sous-titre. */
export type AuthStep = [number, string, string];

export interface AuthLayoutProps {
  steps: AuthStep[];
  /** Numero de l'etape en cours (les precedentes sont cochees). */
  current: number;
  /** Phrase sous le titre ; l'hote du panneau est ajoute a la fin. */
  subtitle?: string;
  /** Nom accessible de la liste des etapes. */
  stepsLabel?: string;
  children: ReactNode;
}

/**
 * Mise en page des ecrans d'authentification (login.html, register.html) : panneau d'etapes a gauche,
 * formulaire a droite. Sous 768 px (login.css), une colonne : bandeau compact (logo, accroche), puis
 * le formulaire en pleine largeur ; badge, phrase et etapes masques.
 */
export function AuthLayout({ steps, current, subtitle = "Connectez-vous en trois étapes pour accéder à", stepsLabel = "Étapes de connexion", children }: AuthLayoutProps) {
  return (
    <div className="auth-layout" style={{ boxSizing: "border-box", background: "#070708" }}>
      <div className="auth-brand" style={{ position: "relative", borderRadius: 24, overflow: "hidden", display: "flex", flexDirection: "column", border: "1px solid var(--border-default)", background: "radial-gradient(70% 55% at 30% 25%,rgba(255,255,255,.07),transparent 70%),linear-gradient(170deg,#18181c,#0d0d10 70%)" }}>
        <span style={{ position: "absolute", inset: 0, backgroundImage: "radial-gradient(rgba(255,255,255,.09) 1px,transparent 1px)", backgroundSize: "18px 18px", maskImage: "radial-gradient(80% 60% at 50% 35%,#000,transparent)", WebkitMaskImage: "radial-gradient(80% 60% at 50% 35%,#000,transparent)", opacity: 0.8 }} />
        <CipheraLogo height={18} color="var(--text-strong)" style={{ position: "relative", alignSelf: "flex-start" }} />
        <div className="auth-brand__spacer" style={{ flex: 1 }} />
        <div className="auth-brand__body" style={{ position: "relative", display: "flex", flexDirection: "column" }}>
          <span className="auth-brand__badge" style={{ width: "fit-content", display: "flex", alignItems: "center", gap: 8, height: 32, padding: "0 14px", borderRadius: 99, background: "var(--surface-raised)", border: "1px solid var(--border-default)", font: "500 13px/1 var(--font-sans)", color: "var(--text-body)", whiteSpace: "nowrap" }}>
            <span style={{ width: 6, height: 6, borderRadius: 99, background: "var(--green-500)" }} />
            Instance auto-hébergée
          </span>
          <span className="auth-brand__title" style={{ fontWeight: 600, color: "var(--text-strong)", maxWidth: 460, textWrap: "balance" }}>
            Votre infrastructure, sur vos serveurs
          </span>
          <span className="auth-brand__subtitle" style={{ font: "400 15px/1.5 var(--font-sans)", color: "var(--text-muted)", maxWidth: 440, overflowWrap: "anywhere" }}>
            {subtitle} {window.location.host}.
          </span>
          <ol className="auth-steps" aria-label={stepsLabel} style={{ listStyle: "none", margin: "14px 0 0", padding: 0, gap: 12 }}>
            {steps.map(([n, title, text]) => {
              const on = n === current;
              const done = n < current;
              return (
                <li key={n} aria-current={on ? "step" : undefined} className="auth-step" style={{ display: "flex", flexDirection: "column", minWidth: 0, boxSizing: "border-box", borderRadius: 16, background: on ? "var(--surface-raised)" : "transparent", border: "1px solid " + (on ? "var(--border-strong)" : "var(--border-subtle)"), transition: "all .3s" }}>
                  <span style={{ width: 26, height: 26, flex: "none", borderRadius: 99, display: "flex", alignItems: "center", justifyContent: "center", background: on ? "#ededed" : done ? "var(--green-500)" : "transparent", border: on || done ? "none" : "1px solid var(--border-strong)", font: "600 12px/1 var(--font-sans)", color: on || done ? "#0b0b0b" : "var(--text-muted)" }}>
                    {done ? <Icon name="Check" size={13} color="#0b0b0b" /> : n}
                  </span>
                  <span style={{ display: "flex", flexDirection: "column", gap: 5, minWidth: 0 }}>
                    <span style={{ font: "600 13px/1.25 var(--font-sans)", color: on ? "var(--text-strong)" : "var(--text-body)" }}>{title}</span>
                    <span style={{ font: "400 12px/1.3 var(--font-sans)", color: "var(--text-subtle)" }}>{text}</span>
                  </span>
                </li>
              );
            })}
          </ol>
        </div>
      </div>

      <div className="auth-form-col" style={{ display: "flex", flexDirection: "column", minHeight: 0 }}>
        <div className="auth-form-wrap" style={{ flex: 1, display: "flex", alignItems: "center", justifyContent: "center" }}>
          <div style={{ width: "100%", maxWidth: 356, display: "flex", flexDirection: "column", gap: 18 }}>{children}</div>
        </div>
      </div>
    </div>
  );
}

/** Textes du panneau de gauche pour une creation de compte (invitation, inscription). */
export const SIGNUP_COPY = { subtitle: "Créez votre compte en trois étapes pour accéder à", stepsLabel: "Étapes de l'inscription" } as const;

/** Etapes d'une creation de compte (invitation, inscription) : le compte cree, la connexion suit. */
export const SIGNUP_STEPS: AuthStep[] = [
  [1, "Inscription", "Vos identifiants"],
  [2, "Vérification", "Confirmez votre identité"],
  [3, "Accès", "Bienvenue sur Ciphera"],
];
