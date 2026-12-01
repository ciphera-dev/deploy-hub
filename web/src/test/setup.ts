import "@testing-library/jest-dom/vitest";
import { configure } from "@testing-library/react";
import { vi } from "vitest";

// Handler commun ajoute a chaque serveur MSW des tests : l'en-tete lit `GET /api/workspace` des
// que la session est ouverte. Un fichier qui ne le prevoit pas recoit une reponse locale (404,
// apparence par defaut) au lieu d'une requete vers le reseau. Les handlers du fichier passent
// avant celui-ci (ordre de `setupServer`, et `server.use` les place en tete).
vi.mock("msw/node", async (importOriginal) => {
  const msw = await importOriginal<typeof import("msw/node")>();
  const { http, HttpResponse } = await import("msw");
  const fallback = http.all("*/api/workspace*", () => HttpResponse.json({ error: { code: "not_found", message: "Instance non configurée." } }, { status: 404 }));
  return { ...msw, setupServer: (...handlers: Parameters<typeof msw.setupServer>) => msw.setupServer(...handlers, fallback) };
});

// findBy*/waitFor : 5 s au lieu d'1 s, pour le premier rendu d'un fichier
// sous charge (chargement paresseux des routes) ; reste sous testTimeout.
configure({ asyncUtilTimeout: 5_000 });


// jsdom ne fournit pas ces API utilisees par Radix (Select, Menu).
Element.prototype.hasPointerCapture ??= () => false;
Element.prototype.setPointerCapture ??= () => undefined;
Element.prototype.releasePointerCapture ??= () => undefined;
Element.prototype.scrollIntoView ??= () => undefined;
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
};
window.scrollTo = () => undefined;
