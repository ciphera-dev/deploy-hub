import { mkdirSync } from "node:fs";
import { join } from "node:path";

import { expect, test, type BrowserContext, type Page } from "@playwright/test";

import { layoutIssues } from "./layout-audit";

/**
 * Controle responsive (R68) : chaque route, et les fenetres principales, a
 * plusieurs largeurs, contre l'API simulee (serveur de developpement,
 * VITE_MSW=1). Pour chaque couple route x largeur :
 * - aucun defilement horizontal de la page ;
 * - aucun texte ni controle qui sort du viewport ou que son conteneur rogne,
 *   sauf dans une zone qui defile volontairement ou un texte a points de
 *   suspension ;
 * - aucun mot coupe en deux d'une ligne a l'autre ;
 * - aucun texte qui en chevauche un autre ;
 * - sur mobile, aucun champ de saisie en police < 16 px (zoom d'iOS au focus).
 *
 * Largeurs : 390 et 820 px par defaut (job e2e) ; CIPHERA_E2E_RESPONSIVE=full
 * pour la matrice 320, 375, 390, 430, 768, 820, 1024, 1280, 1440.
 * CIPHERA_E2E_SHOTS=<dossier> enregistre une capture par couple.
 */

const FULL = [320, 375, 390, 430, 768, 820, 1024, 1280, 1440];
const QUICK = [390, 820];
const WIDTHS = process.env.CIPHERA_E2E_RESPONSIVE === "full" ? FULL : QUICK;
const SHOTS = process.env.CIPHERA_E2E_SHOTS;

const P1 = "00000000-0000-4000-8000-000000000001";
const D1 = "10000000-0000-4000-8000-000000004821";
/** Serveur distant de l'API simulee (src/mocks/fixtures/servers.ts). */
const SRV = "00000000-0000-4000-8000-00000000a002";
const IN_A_DAY = Math.floor(Date.now() / 1000) + 86_400;

/**
 * Reponses des routes que l'API simulee ne couvre pas (session, ecrans
 * d'authentification et d'installation) : sans elles, ces ecrans resteraient
 * vides ou en erreur et le controle ne verrait rien.
 */
const STUBS: [RegExp, unknown][] = [
  [/\/api\/me$/, { id: "u1", name: "Kayron Martin", email: "kayron@example.com", role: "owner", language: "fr", csrf_token: "csrf-e2e", mfa_enrollment_required: false, avatar_url: null }],
  [/\/api\/me\/sessions$/, []],
  [/\/api\/me\/notification-prefs$/, { deploy_failed: true, deploy_succeeded: false, cert_expiring: true, server_unreachable: true, weekly_digest: false }],
  [/\/api\/me\/webauthn$/, { available: true, credentials: [] }],
  [/\/api\/auth\/webauthn\/status$/, { available: true }],
  [/\/api\/auth\/mfa\/methods$/, { totp: true, webauthn: false, recovery: true }],
  [/\/api\/auth\/register$/, { public_signup: true }],
  [/\/api\/auth\/password\/forgot$/, { email_available: true }],
  [/\/api\/auth\/invitations\/[^/]+$/, { email: "lina.moreau@example.com", name: "Lina Moreau", role: "developer", expires_at: IN_A_DAY }],
  [/\/api\/auth\/password\/reset\/[^/]+$/, { email: "lina.moreau@example.com", expires_at: IN_A_DAY }],
  [/\/api\/auth\/email-verification\/[^/]+$/, { email: "lina.moreau@example.com", expires_at: IN_A_DAY, purpose: "signup" }],
  [/\/api\/setup\/status$/, { initialized: false }],
  [
    /\/api\/setup\/checks$/,
    {
      checks: [
        { id: "database", ok: true, warning: false, detail: "Base de données joignable." },
        { id: "tls", ok: true, warning: true, detail: "Certificat auto-signé : remplacez-le par un domaine." },
        { id: "data_dir", ok: true, warning: false, detail: "Dossier de données accessible en écriture." },
        { id: "docker", ok: true, warning: false, detail: "Docker Engine 27 joignable." },
      ],
    },
  ],
];

async function stubApi(context: BrowserContext, extra: [RegExp, unknown][] = []) {
  await context.route(/\/api\//, async (route) => {
    const path = new URL(route.request().url()).pathname;
    const stub = [...extra, ...STUBS].find(([re]) => re.test(path));
    if (stub) return route.fulfill({ json: stub[1] });
    return route.fallback();
  });
}

interface Scenario {
  name: string;
  path: string;
  /** Ce qui doit etre affiche avant le controle. */
  ready: (page: Page) => Promise<void>;
  /** Interaction avant le controle (ouvrir une fenetre, avancer d'une etape). */
  act?: (page: Page, width: number) => Promise<void>;
  /** Scenario de l'API simulee (cle localStorage lue par src/mocks/handlers.ts). */
  storage?: Record<string, string>;
  /** Reponses propres au scenario, prioritaires sur STUBS. */
  stubs?: [RegExp, unknown][];
}

const heading = (name: string | RegExp) => async (page: Page) => {
  await expect(page.getByRole("heading", { name }).first()).toBeAttached();
};
const text = (value: string | RegExp) => async (page: Page) => {
  await expect(page.getByText(value).first()).toBeAttached();
};

async function openWorkspaceMenu(page: Page) {
  await page.getByRole("button", { name: "Ciphera", exact: true }).first().click();
  await expect(page.getByRole("dialog", { name: "Espaces" })).toBeVisible();
}

async function openWorkspaceEditor(page: Page) {
  await openWorkspaceMenu(page);
  await page.getByRole("button", { name: /^Modifier l'espace/ }).click();
  const dialog = page.getByRole("dialog", { name: "Modifier l'espace" });
  await expect(dialog).toBeVisible();
  return dialog;
}

/** Ouvre « Ajouter un serveur » et passe l'etape du nom. */
async function openAddServer(page: Page) {
  await page.getByRole("button", { name: "Ajouter un serveur" }).click();
  const dialog = page.getByRole("dialog", { name: "Ajouter un serveur" });
  await dialog.getByRole("textbox", { name: "Nom du serveur" }).fill("srv-par-03");
  await dialog.getByRole("button", { name: "Continuer" }).click();
  return dialog;
}

/**
 * Agrandit la fenetre a la hauteur de tout le contenu : il defile dans <main>
 * (et dans une fenetre ouverte), et ce qui est sous la ligne de flottaison
 * doit aussi etre controle (chevauchements compris).
 */
async function fitToContent(page: Page) {
  for (let i = 0; i < 3; i++) {
    const extra = await page.evaluate(() =>
      Math.max(0, ...Array.from(document.querySelectorAll("main, [role='dialog']")).map((m) => m.scrollHeight - m.clientHeight)),
    );
    if (extra <= 1) return;
    const size = page.viewportSize()!;
    await page.setViewportSize({ width: size.width, height: Math.min(8000, size.height + extra) });
    await page.waitForTimeout(200);
  }
}

const SCENARIOS: Scenario[] = [
  // Authentification et installation
  { name: "connexion", path: "/login", ready: heading("Connectez-vous à Ciphera") },
  { name: "connexion-expiree", path: "/login?expired=1", ready: heading("Session expirée") },
  { name: "second-facteur", path: "/2fa", ready: text("Votre infrastructure, sur vos serveurs") },
  {
    name: "2fa-obligatoire",
    path: "/2fa-setup",
    stubs: [[/\/api\/me$/, { id: "u1", name: "Kayron Martin", email: "kayron@example.com", role: "developer", language: "fr", csrf_token: "csrf-e2e", mfa_enrollment_required: true, avatar_url: null }]],
    ready: async (page) => expect(page.getByRole("dialog")).toBeVisible(),
  },
  { name: "inscription", path: "/register", ready: async (page) => expect(page.locator("h1").first()).toBeAttached() },
  { name: "mot-de-passe-oublie", path: "/reset", ready: async (page) => expect(page.locator("h1").first()).toBeAttached() },
  { name: "reinitialisation", path: "/reset/jeton-factice", ready: async (page) => expect(page.locator("h1").first()).toBeAttached() },
  { name: "invitation", path: "/invite/jeton-factice", ready: async (page) => expect(page.locator("h1").first()).toBeAttached() },
  { name: "verification-email", path: "/verify-email/jeton-factice", ready: async (page) => expect(page.locator("h1").first()).toBeAttached() },
  { name: "installation", path: "/setup#token=jeton-factice", ready: text("Base de données joignable.") },
  // Panneau
  { name: "vue-ensemble", path: "/", ready: text("Déploiements récents") },
  { name: "projets", path: "/projects", ready: text("ciphera-web") },
  {
    name: "nouveau-projet",
    path: "/projects",
    ready: text("ciphera-web"),
    act: async (page) => {
      await page.getByRole("button", { name: "Importer un dépôt" }).click();
      await expect(page.getByRole("dialog", { name: "Nouveau projet" })).toBeVisible();
    },
  },
  {
    name: "nouveau-projet-configuration",
    path: "/projects",
    ready: text("ciphera-web"),
    act: async (page) => {
      await page.getByRole("button", { name: "Importer un dépôt" }).click();
      const dialog = page.getByRole("dialog", { name: "Nouveau projet" });
      await dialog.getByRole("textbox", { name: "Dépôt GitHub" }).fill("ciphera/exemple");
      await dialog.getByRole("button", { name: "Continuer" }).click();
      await expect(dialog.getByText("Méthode de build")).toBeVisible();
    },
  },
  {
    // Analyse Compose (C2) : encadré des adaptations, variables, port et domaine.
    name: "nouveau-projet-compose",
    path: "/projects",
    ready: text("ciphera-web"),
    storage: { "ciphera.msw.github": "all" },
    act: async (page) => {
      await page.getByRole("button", { name: "Importer un dépôt" }).click();
      const dialog = page.getByRole("dialog", { name: "Nouveau projet" });
      await dialog.getByRole("button", { name: "Importer acme/web" }).click();
      await dialog.getByRole("button", { name: /Compose/ }).click();
      await expect(dialog.getByRole("region", { name: "Variables à renseigner" })).toBeVisible();
      await dialog.getByText("Gardé tel quel (1)").click();
      await dialog.getByText("Avec une valeur par défaut (1)").click();
    },
  },
  {
    // Bases attendues (D11) : analyse env-analysis d'un projet Railpack (API simulee) ; moteur
    // devine avec ses variables liees, et Redis en « J'utilise ma propre base » (adresse saisie).
    name: "nouveau-projet-base-attendue",
    path: "/projects",
    ready: text("ciphera-web"),
    storage: { "ciphera.msw.github": "all" },
    act: async (page) => {
      await page.getByRole("button", { name: "Importer un dépôt" }).click();
      const dialog = page.getByRole("dialog", { name: "Nouveau projet" });
      await dialog.getByRole("button", { name: "Importer acme/web" }).click();
      const pg = dialog.getByRole("region", { name: "Base de données DATABASE_URL" });
      await expect(pg).toBeVisible();
      await expect(pg.getByRole("combobox", { name: "Version de DATABASE_URL" })).toBeVisible();
      const redis = dialog.getByRole("region", { name: "Base de données REDIS_URL" });
      await redis.getByRole("checkbox", { name: "J'utilise ma propre base" }).check();
      await expect(redis.getByLabel("REDIS_URL")).toBeVisible();
    },
  },
  { name: "projet", path: `/projects/${P1}`, ready: text("Activité récente") },
  {
    name: "projet-selecteur-ouvert",
    path: `/projects/${P1}`,
    ready: text("Activité récente"),
    act: async (page) => {
      await page.getByRole("combobox", { name: "Environnement" }).click();
      await expect(page.getByRole("option", { name: /^staging/ })).toBeVisible();
    },
  },
  {
    name: "nouvel-environnement",
    path: `/projects/${P1}`,
    ready: text("Activité récente"),
    act: async (page) => {
      await page.getByRole("combobox", { name: "Environnement" }).click();
      await page.getByRole("option", { name: /Nouvel environnement/ }).click();
      const dialog = page.getByRole("dialog", { name: "Nouvel environnement" });
      await expect(dialog.getByRole("combobox", { name: "Serveur" })).toBeVisible();
    },
  },
  { name: "environnements", path: `/projects/${P1}/environments`, ready: heading("Environnements") },
  {
    name: "deplacement-en-cours",
    path: `/projects/${P1}/environments`,
    ready: text("vise encore l'ancien serveur"),
    storage: { "ciphera.msw.environments": "moving" },
  },
  { name: "projet-services", path: `/projects/${P1}/services`, ready: heading("ciphera-web") },
  { name: "projet-deploiements", path: `/projects/${P1}/deployments`, ready: heading("ciphera-web") },
  { name: "projet-journaux", path: `/projects/${P1}/logs`, ready: heading("ciphera-web") },
  { name: "projet-domaines", path: `/projects/${P1}/domains`, ready: text("app.example.com") },
  {
    name: "projet-domaine-ouvert",
    path: `/projects/${P1}/domains`,
    ready: text("app.example.com"),
    act: async (page) => {
      await page.getByTestId("domain-app.example.com").getByText("app.example.com").first().click();
      await expect(page.getByText("Configuration DNS").first()).toBeVisible();
    },
  },
  {
    name: "projet-domaine-ajout",
    path: `/projects/${P1}/domains`,
    ready: text("app.example.com"),
    act: async (page) => {
      await page.getByRole("button", { name: "Ajouter un domaine" }).click();
      await expect(page.getByRole("dialog", { name: "Ajouter un domaine" })).toBeVisible();
    },
  },
  { name: "projet-git", path: `/projects/${P1}/git`, ready: heading("ciphera-web") },
  { name: "projet-variables", path: `/projects/${P1}/variables`, ready: heading("ciphera-web") },
  { name: "deploiements", path: "/deployments", ready: text("Push sur main") },
  {
    name: "deploiement-deplie",
    path: "/deployments",
    ready: text("Push sur main"),
    act: async (page) => {
      await page.getByRole("button", { name: /^Détails de #/ }).first().click();
      await expect(page.getByText("Clonage").first()).toBeVisible();
    },
  },
  { name: "deploiement", path: `/deployments/${D1}`, ready: text("Clonage") },
  { name: "monitoring", path: "/monitoring", ready: heading("Monitoring") },
  { name: "serveurs", path: "/servers", ready: text("srv-fra-01") },
  // Bases de donnees : liste, base depliee (Connexion, Sauvegardes), fenetre de creation.
  { name: "bases", path: "/databases", ready: text("prod-main") },
  {
    name: "base-depliee",
    path: "/databases",
    ready: text("prod-main"),
    act: async (page) => {
      await page.getByRole("button", { name: "prod-main", exact: true }).click();
      await expect(page.getByRole("region", { name: "Connexion" })).toBeVisible();
    },
  },
  {
    name: "nouvelle-base",
    path: "/databases",
    ready: text("prod-main"),
    act: async (page) => {
      await page.getByRole("button", { name: "Nouvelle base" }).first().click();
      await expect(page.getByRole("dialog", { name: "Nouvelle base de données" })).toBeVisible();
    },
  },
  {
    // Fenetre d'ajout a l'etape de la commande (compte a rebours, sondage de l'etat).
    name: "ajouter-un-serveur",
    path: "/servers",
    ready: text("srv-fra-01"),
    act: async (page) => {
      const dialog = await openAddServer(page);
      await dialog.getByLabel("Votre mot de passe").fill("mot-de-passe-factice");
      await dialog.getByRole("button", { name: "Créer la commande" }).click();
      await expect(dialog.getByText(/Le jeton expire dans/)).toBeVisible();
    },
  },
  {
    name: "ajouter-un-serveur-lien-ferme",
    path: "/servers",
    ready: text("srv-fra-01"),
    storage: { "ciphera.msw.servers": "link-closed" },
    act: async (page) => {
      const dialog = await openAddServer(page);
      await dialog.getByLabel("Votre mot de passe").fill("mot-de-passe-factice");
      await dialog.getByRole("button", { name: "Créer la commande" }).click();
      await expect(dialog.getByRole("alert")).toBeVisible();
    },
  },
  // Page d'un serveur (actions, mesures, informations, cles, historique) et cles SSH de l'instance.
  { name: "serveur", path: `/servers/${SRV}`, ready: heading("srv-fra-01") },
  {
    name: "serveur-redemarrer",
    path: `/servers/${SRV}`,
    ready: heading("srv-fra-01"),
    act: async (page) => {
      await page.getByRole("region", { name: "Actions sur le serveur" }).getByRole("button", { name: /^Redémarrer/ }).click();
      await expect(page.getByRole("dialog", { name: "Redémarrer le serveur ?" })).toBeVisible();
    },
  },
  { name: "cles-ssh", path: "/servers?tab=keys", ready: text("Portable de Lina") },
  {
    // Paire generee dans le navigateur : cle publique affichee, cle privee a telecharger.
    name: "ajouter-une-cle-ssh",
    path: "/servers?tab=keys",
    ready: text("Portable de Lina"),
    act: async (page) => {
      await page.getByRole("button", { name: "Ajouter une clé" }).click();
      const dialog = page.getByRole("dialog", { name: "Ajouter une clé SSH" });
      await dialog.getByRole("radio", { name: /Générer une paire/ }).check();
      await dialog.getByRole("textbox", { name: "Nom de la clé" }).fill("Poste de démonstration");
      await dialog.getByRole("button", { name: "Générer la paire" }).click();
      await expect(dialog.getByTestId("generated-public-key")).toBeVisible();
    },
  },
  { name: "connecteurs", path: "/connectors", ready: text("GitHub") },
  {
    name: "connecteur-github",
    path: "/connectors",
    storage: { "ciphera.msw.github": "several" },
    ready: text("GitHub"),
    act: async (page) => {
      await page.getByRole("button", { name: "Configurer" }).first().click();
      await expect(page.getByRole("dialog", { name: "Configuration de GitHub" })).toBeVisible();
    },
  },
  { name: "variables", path: "/variables", ready: heading(/Variables/) },
  {
    name: "variable-globale-nouvelle",
    path: "/variables",
    ready: heading(/Variables/),
    act: async (page) => {
      await page.getByRole("button", { name: "Nouvelle variable" }).click();
      await expect(page.getByRole("dialog", { name: "Nouvelle variable globale" })).toBeVisible();
    },
  },
  { name: "profil", path: "/profile", ready: text("kayron@example.com") },
  { name: "parametres-general", path: "/settings/general", ready: text("Organisation") },
  { name: "parametres-domaine", path: "/settings/panel-domain", ready: text("Domaine principal") },
  { name: "parametres-deploiements", path: "/settings/deployments", ready: heading("Paramètres") },
  { name: "parametres-notifications", path: "/settings/notifications", ready: text("Serveur SMTP") },
  { name: "parametres-securite", path: "/settings/security", ready: heading("Paramètres") },
  { name: "parametres-equipe", path: "/settings/team", ready: text("Rôles et permissions") },
  {
    name: "parametres-equipe-invitation",
    path: "/settings/team",
    ready: text("Rôles et permissions"),
    act: async (page) => {
      await page.getByRole("button", { name: "Inviter", exact: true }).click();
      await expect(page.getByRole("dialog", { name: "Inviter un membre" })).toBeVisible();
    },
  },
  { name: "parametres-danger", path: "/settings/danger", ready: text("Supprimer l'organisation") },
  { name: "raccourcis", path: "/shortcuts", ready: heading(/Raccourcis/) },
  { name: "page-introuvable", path: "/cette/page/nexiste/pas", ready: heading("Page introuvable") },
  {
    name: "menu-compte",
    path: "/",
    ready: text("Déploiements récents"),
    act: async (page) => {
      await page.getByRole("button", { name: "Mon compte", exact: true }).click();
      await expect(page.getByRole("menu")).toBeVisible();
    },
  },
  // Espace (R67) : menu « Espaces » de l'en-tete et fenetre « Modifier l'espace ».
  { name: "menu-espaces", path: "/", ready: text("Déploiements récents"), act: openWorkspaceMenu },
  { name: "modifier-espace", path: "/", ready: text("Déploiements récents"), act: async (page) => void (await openWorkspaceEditor(page)) },
  {
    name: "modifier-espace-personnalise",
    path: "/",
    ready: text("Déploiements récents"),
    act: async (page) => {
      const dialog = await openWorkspaceEditor(page);
      await dialog.getByText("Personnalisé", { exact: true }).click();
    },
  },
  {
    name: "feuille-plus",
    path: "/",
    ready: text("Déploiements récents"),
    act: async (page, width) => {
      if (width >= 768) return;
      await page.getByRole("button", { name: "Plus" }).click();
      await expect(page.getByRole("dialog")).toBeVisible();
    },
  },
];

for (const width of WIDTHS) {
  const mobile = width < 768;
  test.describe(`${width} px`, () => {
    test.use({ viewport: { width, height: mobile ? 844 : 1000 }, isMobile: mobile, hasTouch: width < 1024 });

    for (const s of SCENARIOS) {
      test(`${s.name} (${s.path})`, async ({ page, context }) => {
        await stubApi(context, s.stubs);
        if (s.storage) {
          await context.addInitScript((entries) => {
            for (const [k, v] of Object.entries(entries)) localStorage.setItem(k, v);
          }, s.storage);
        }
        await page.goto(s.path);
        await s.ready(page);
        await s.act?.(page, width);
        await page.evaluate(() => document.fonts.ready);
        // Animations d'entree (fenetres, etapes) terminees avant de mesurer.
        await page.waitForTimeout(300);
        await fitToContent(page);
        const issues = await page.evaluate(layoutIssues, mobile);
        if (SHOTS) {
          mkdirSync(SHOTS, { recursive: true });
          await page.screenshot({ path: join(SHOTS, `${s.name}-${width}.png`) });
        }
        expect(issues, `${s.path} à ${width} px`).toEqual([]);
      });
    }
  });
}
