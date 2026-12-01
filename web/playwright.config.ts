import { defineConfig, devices } from "@playwright/test";

/**
 * Deux modes :
 * - par defaut : la SPA construite servie par `vite preview` (e2e/*.spec.ts,
 *   sans golden-path), plus le controle responsive (e2e/responsive.spec.ts)
 *   contre le serveur de developpement avec l'API simulee (VITE_MSW=1) ;
 * - `CIPHERA_E2E_URL` defini : parcours golden-path contre une instance
 *   reelle installee par install/tests/golden-path/setup.sh (job CI
 *   e2e-golden-path), panneau en certificat auto-signe.
 *
 * Controle responsive : 390 et 820 px par defaut. CIPHERA_E2E_RESPONSIVE
 * ne lance que lui (sans build ni `vite preview`) : `quick` (390 et 820 px)
 * ou `full` (matrice 320 a 1440 px) ; `none` lance la suite existante seule
 * (un seul serveur, `vite preview`).
 */
const instance = process.env.CIPHERA_E2E_URL;
const responsiveMode = process.env.CIPHERA_E2E_RESPONSIVE;
const responsiveOnly = Boolean(responsiveMode) && responsiveMode !== "none";
const withResponsive = responsiveMode !== "none";

const preview = {
  command: "npm run build && npx vite preview --port 4173 --strictPort",
  url: "http://localhost:4173",
  reuseExistingServer: true,
  timeout: 120_000,
};
const devWithMocks = {
  command: "npx vite --port 4174 --strictPort",
  url: "http://localhost:4174",
  env: { VITE_MSW: "1" },
  // Jamais reutilise en CI ; en local, un vite deja lance sur 4174 doit l'avoir ete avec VITE_MSW=1.
  reuseExistingServer: !process.env.CI,
  timeout: 120_000,
};

export default instance
  ? defineConfig({
      testDir: "./e2e",
      testMatch: "golden-path.spec.ts",
      outputDir: "./test-results",
      reporter: [["list"], ["html", { outputFolder: "playwright-report", open: "never" }]],
      workers: 1,
      retries: 0,
      use: { baseURL: instance, ignoreHTTPSErrors: true, trace: "retain-on-failure", screenshot: "only-on-failure", video: "retain-on-failure" },
      projects: [{ name: "golden-path", use: { ...devices["Desktop Chrome"] } }],
    })
  : defineConfig({
      testDir: "./e2e",
      testIgnore: "golden-path.spec.ts",
      outputDir: "./test-results",
      reporter: [["html", { outputFolder: "playwright-report", open: "never" }]],
      use: { baseURL: "http://localhost:4173" },
      projects: [
        ...(responsiveOnly ? [] : [{ name: "chromium", testIgnore: ["golden-path.spec.ts", "responsive.spec.ts"], use: { ...devices["Desktop Chrome"] } }]),
        // Ecrans remplis par l'API simulee : seul le serveur de developpement charge MSW.
        ...(withResponsive ? [{ name: "responsive", testMatch: "responsive.spec.ts", use: { ...devices["Desktop Chrome"], baseURL: "http://localhost:4174" } }] : []),
      ],
      webServer: responsiveOnly ? [devWithMocks] : withResponsive ? [preview, devWithMocks] : [preview],
    });
