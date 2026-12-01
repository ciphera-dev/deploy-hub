import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { fatalError } from "@/app/errors/fatal-error-store";
import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { emptyInstanceOverview } from "@/mocks/fixtures/dashboard";

import { setThemePreview } from "./theme";

const ME = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-test-alice" };
const WS = {
  id: "00000000-0000-4000-8000-000000000001",
  name: "Acme",
  slug: "acme",
  members: 8,
  avatar_color: 0,
  avatar_url: null as string | null,
  theme: { preset: "default" } as { preset: string; colors?: string[] },
  can_edit: true,
};

let workspace = { ...WS };
let patches: unknown[] = [];
let uploads: { type: string | null; size: number }[] = [];
let deletes = 0;
let patchReply: { status: number; body: Record<string, unknown> } | null = null;

const server = setupServer(
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/overview", () => HttpResponse.json(emptyInstanceOverview())),
  http.get("*/api/me", () => HttpResponse.json(ME)),
  http.get("*/api/workspace", () => HttpResponse.json(workspace)),
  http.patch("*/api/workspace", async ({ request }) => {
    const body = (await request.json()) as Record<string, unknown>;
    patches.push(body);
    if (patchReply) return HttpResponse.json(patchReply.body, { status: patchReply.status });
    workspace = { ...workspace, ...(body as object) };
    return HttpResponse.json(workspace);
  }),
  http.put("*/api/workspace/avatar", async ({ request }) => {
    uploads.push({ type: request.headers.get("content-type"), size: (await request.arrayBuffer()).byteLength });
    workspace = { ...workspace, avatar_url: "/api/workspace/avatar?v=2" };
    return HttpResponse.json({ avatar_url: workspace.avatar_url });
  }),
  http.delete("*/api/workspace/avatar", () => {
    deletes += 1;
    workspace = { ...workspace, avatar_url: null };
    return new HttpResponse(null, { status: 204 });
  }),
);

function mount(url = "/projects") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

function setViewport(width: number) {
  window.matchMedia = ((query: string) => {
    const max = /max-width:\s*([\d.]+)px/.exec(query);
    return { matches: max ? width <= Number(max[1]) : false, media: query, addEventListener: () => undefined, removeEventListener: () => undefined } as unknown as MediaQueryList;
  }) as typeof window.matchMedia;
}

const shell = () => document.querySelector<HTMLElement>(".app-shell")!;
const glow = () => shell().style.getPropertyValue("--ws-glow-0");
const DEFAULT_GLOW = "rgba(124,77,255,0.28)";
const OCEAN_GLOW = "rgba(37,99,235,0.28)";

async function openEditor() {
  fireEvent.click(await screen.findByRole("button", { name: "Acme" }));
  const menu = await screen.findByRole("group", { name: "Espaces" });
  fireEvent.click(within(menu).getByRole("button", { name: "Modifier l'espace Acme" }));
  return screen.findByRole("dialog", { name: "Modifier l'espace" });
}

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  fatalError.clear();
  setCsrfToken(null);
  setThemePreview(null);
  workspace = { ...WS };
  patches = [];
  uploads = [];
  deletes = 0;
  patchReply = null;
});
afterEach(() => {
  server.resetHandlers();
  // @ts-expect-error retour a l'absence de matchMedia (jsdom)
  delete window.matchMedia;
});

it("le menu « Espaces » liste l'espace courant (nom, membres, coche) et son crayon ouvre la fenetre", async () => {
  mount();
  const pill = await screen.findByRole("button", { name: "Acme" });
  expect(pill).not.toHaveAttribute("aria-disabled");
  fireEvent.click(pill);
  const menu = await screen.findByRole("group", { name: "Espaces" });
  expect(within(menu).getByText("Acme")).toBeInTheDocument();
  expect(within(menu).getByText("8 membres")).toBeInTheDocument();
  expect(within(menu).getByText("Espace courant")).toBeInTheDocument();
  // Une seule organisation par instance : aucune creation d'espace.
  expect(screen.queryByText(/Créer un espace/)).toBeNull();
  fireEvent.click(within(menu).getByRole("button", { name: "Modifier l'espace Acme" }));
  const dialog = await screen.findByRole("dialog", { name: "Modifier l'espace" });
  const name = within(dialog).getByLabelText("Nom de l'espace");
  expect(name).toHaveValue("Acme");
  await waitFor(() => expect(name).toHaveFocus());
  // Identifiant reel de l'organisation, sans domaine invente.
  expect(within(dialog).getByText("acme")).toBeInTheDocument();
  expect(within(dialog).queryByText(/Depuis un lien/)).toBeNull();
  expect(within(dialog).getByText(/PNG, JPG ou WebP/)).toBeInTheDocument();
  expect(within(dialog).getByText("Visible par tous les membres")).toBeInTheDocument();
});

it("sans droit de modification (lecture seule) : menu sans crayon", async () => {
  workspace = { ...WS, can_edit: false };
  mount();
  fireEvent.click(await screen.findByRole("button", { name: "Acme" }));
  const menu = await screen.findByRole("group", { name: "Espaces" });
  expect(within(menu).queryByRole("button", { name: /Modifier/ })).toBeNull();
});

it("apercu en direct ; Annuler rend le theme enregistre sans rien envoyer", async () => {
  mount();
  const dialog = await openEditor();
  await waitFor(() => expect(glow()).toBe(DEFAULT_GLOW));
  fireEvent.click(within(dialog).getByRole("radio", { name: /Océan/ }));
  expect(within(dialog).getByRole("radio", { name: /Océan/ })).toHaveAttribute("aria-checked", "true");
  await waitFor(() => expect(glow()).toBe(OCEAN_GLOW));
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(glow()).toBe(DEFAULT_GLOW));
  expect(patches).toEqual([]);
  // Focus rendu a la pilule de l'espace.
  await waitFor(() => expect(screen.getByRole("button", { name: "Acme" })).toHaveFocus());
});

it("Echap ferme la fenetre et rend le theme enregistre", async () => {
  mount();
  const dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("radio", { name: /Braise/ }));
  await waitFor(() => expect(glow()).toBe("rgba(239,68,68,0.28)"));
  fireEvent.keyDown(dialog, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(glow()).toBe(DEFAULT_GLOW));
  expect(patches).toEqual([]);
});

it("Enregistrer envoie nom et theme ; l'en-tete garde le nouveau theme", async () => {
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "  Nord  " } });
  fireEvent.click(within(dialog).getByRole("radio", { name: /Océan/ }));
  fireEvent.click(within(dialog).getByRole("radio", { name: "Couleur 3" }));
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(patches).toEqual([{ name: "Nord", avatar_color: 2, theme: { preset: "ocean" } }]);
  expect(await screen.findByRole("button", { name: "Nord" })).toBeInTheDocument();
  await waitFor(() => expect(glow()).toBe(OCEAN_GLOW));
  expect(uploads).toEqual([]);
});

it("Personnalisé : deux couleurs validees, appliquees par le CSSOM et envoyees", async () => {
  mount();
  const dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("radio", { name: /Personnalisé/ }));
  const left = within(dialog).getByLabelText(/Couleur gauche/);
  fireEvent.change(left, { target: { value: "#112233" } });
  await waitFor(() => expect(glow()).toBe("rgba(17,34,51,0.28)"));
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(patches).toHaveLength(1));
  expect(patches[0]).toEqual({ theme: { preset: "custom", colors: ["#112233", "#f97316"] } });
});

it("une erreur du serveur s'affiche et la fenetre reste ouverte", async () => {
  patchReply = { status: 422, body: { error: { code: "validation_failed", message: "Nom de l'organisation : 1 à 100 caractères." } } };
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "Autre" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  expect(await within(dialog).findByRole("alert")).toHaveTextContent("Nom de l'organisation : 1 à 100 caractères.");
  expect(screen.getByRole("dialog", { name: "Modifier l'espace" })).toBeInTheDocument();
});

it("nom vide : Enregistrer reste inactif", async () => {
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "   " } });
  expect(within(dialog).getByRole("button", { name: "Enregistrer" })).toBeDisabled();
});

it("image : format lu dans les octets, apercu en data:, envoi a l'enregistrement", async () => {
  mount();
  const dialog = await openEditor();
  const input = within(dialog).getByLabelText("Choisir une image");
  // SVG deguise en PNG : refuse avant tout envoi.
  const svg = new File(["<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>"], "logo.png", { type: "image/png" });
  fireEvent.change(input, { target: { files: [svg] } });
  expect(await within(dialog).findByRole("alert")).toHaveTextContent("Formats acceptés : PNG, JPEG ou WebP.");
  // Trop gros.
  const big = new File([new Uint8Array(512 * 1024 + 1)], "big.png", { type: "image/png" });
  fireEvent.change(input, { target: { files: [big] } });
  await waitFor(() => expect(within(dialog).getByRole("alert")).toHaveTextContent("512 Ko"));
  // PNG reel (signature seule suffit cote client ; le serveur decode et re-encode).
  const png = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])], "logo.svg", { type: "image/svg+xml" });
  fireEvent.change(input, { target: { files: [png] } });
  await waitFor(() => expect(within(dialog).queryByRole("alert")).toBeNull());
  // Apercu en data: avec le type detecte (et non celui annonce par le fichier).
  await waitFor(() => expect(dialog.querySelector<HTMLImageElement>(".ws-modal__avatar img")?.src).toMatch(/^data:image\/png;base64,/));
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(uploads).toEqual([{ type: "application/octet-stream", size: 11 }]);
  expect(patches).toEqual([]);
});

it("Retirer l'image enregistree la supprime a l'enregistrement", async () => {
  workspace = { ...WS, avatar_url: "/api/workspace/avatar?v=1" };
  mount();
  const dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("button", { name: "Retirer" }));
  // Sans image : les pastilles de couleur reviennent.
  expect(within(dialog).getByRole("radiogroup", { name: "Couleur de l'avatar" })).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(deletes).toBe(1));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("focus piege : Tab depuis le dernier element revient au premier, Maj+Tab depuis le premier va au dernier", async () => {
  mount();
  const dialog = await openEditor();
  const close = within(dialog).getByRole("button", { name: "Fermer" });
  const save = within(dialog).getByRole("button", { name: "Enregistrer" });
  save.focus();
  expect(save).toHaveFocus();
  fireEvent.keyDown(save, { key: "Tab" });
  await waitFor(() => expect(close).toHaveFocus());
  fireEvent.keyDown(close, { key: "Tab", shiftKey: true });
  await waitFor(() => expect(save).toHaveFocus());
  // Le focus ne quitte jamais la fenetre.
  expect(dialog.contains(document.activeElement)).toBe(true);
});

it("groupes radio : un seul arret de tabulation, fleches pour changer (apercu compris)", async () => {
  mount();
  const dialog = await openEditor();
  const themes = within(dialog).getByRole("radiogroup", { name: "Couleurs du dashboard" });
  const radios = within(themes).getAllByRole("radio");
  expect(radios).toHaveLength(7);
  // Un seul arret de tabulation pour tout le groupe (le groupe, ou l'element courant).
  const stops = (group: HTMLElement, items: HTMLElement[]) => [group, ...items].filter((el) => el.tabIndex === 0).length;
  expect(stops(themes, radios)).toBe(1);
  expect(radios[0]).toHaveAttribute("aria-checked", "true");
  radios[0]!.focus();
  fireEvent.keyDown(radios[0]!, { key: "ArrowRight" });
  await waitFor(() => expect(radios[1]).toHaveFocus());
  await waitFor(() => expect(radios[1]).toHaveAttribute("aria-checked", "true"));
  await waitFor(() => expect(glow()).toBe(OCEAN_GLOW));
  const colors = within(dialog).getByRole("radiogroup", { name: "Couleur de l'avatar" });
  const dots = within(colors).getAllByRole("radio");
  expect(stops(colors, dots)).toBe(1);
  dots[0]!.focus();
  fireEvent.keyDown(dots[0]!, { key: "ArrowRight" });
  await waitFor(() => expect(dots[1]).toHaveAttribute("aria-checked", "true"));
});

it("fermeture par X ou par un clic hors de la fenetre : theme enregistre rendu, rien d'envoye", async () => {
  mount();
  let dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("radio", { name: /Océan/ }));
  await waitFor(() => expect(glow()).toBe(OCEAN_GLOW));
  fireEvent.click(within(dialog).getByRole("button", { name: "Fermer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(glow()).toBe(DEFAULT_GLOW));

  dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("radio", { name: /Aurore/ }));
  await waitFor(() => expect(glow()).not.toBe(DEFAULT_GLOW));
  const overlay = document.querySelector<HTMLElement>(".ws-modal__overlay")!;
  fireEvent.pointerDown(overlay);
  fireEvent.pointerUp(overlay);
  fireEvent.click(overlay);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(glow()).toBe(DEFAULT_GLOW));
  expect(patches).toEqual([]);
});

it("pendant l'enregistrement, ni Annuler, ni X, ni Echap ne ferment la fenetre", async () => {
  let release: () => void = () => undefined;
  server.use(
    http.patch("*/api/workspace", async ({ request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      patches.push(body);
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      workspace = { ...workspace, ...(body as object) };
      return HttpResponse.json(workspace);
    }),
  );
  mount();
  const dialog = await openEditor();
  fireEvent.click(within(dialog).getByRole("radio", { name: /Océan/ }));
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(patches).toHaveLength(1));
  expect(within(dialog).getByRole("button", { name: "Annuler" })).toBeDisabled();
  expect(within(dialog).getByRole("button", { name: "Fermer" })).toBeDisabled();
  fireEvent.keyDown(dialog, { key: "Escape" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  expect(screen.getByRole("dialog", { name: "Modifier l'espace" })).toBeInTheDocument();
  // L'apercu reste celui en cours d'enregistrement.
  expect(glow()).toBe(OCEAN_GLOW);
  release();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(glow()).toBe(OCEAN_GLOW));
});

it("PATCH reussi puis image refusee : message explicite, fenetre ouverte, second essai sans renvoyer le nom", async () => {
  server.use(http.put("*/api/workspace/avatar", () => HttpResponse.json({ error: { code: "validation_failed", message: "Image trop petite ou trop allongée : 16 x 16 pixels au moins, rapport 4:1 au plus." } }, { status: 422 })));
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "Nord" } });
  const png = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])], "logo.png", { type: "image/png" });
  fireEvent.change(within(dialog).getByLabelText("Choisir une image"), { target: { files: [png] } });
  await waitFor(() => expect(dialog.querySelector<HTMLImageElement>(".ws-modal__avatar img")?.src).toMatch(/^data:image\/png;base64,/));
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  const alert = await within(dialog).findByRole("alert");
  expect(alert).toHaveTextContent("Nom et couleurs enregistrés. L'image n'a pas pu être enregistrée : Image trop petite ou trop allongée");
  expect(screen.getByRole("dialog", { name: "Modifier l'espace" })).toBeInTheDocument();
  expect(patches).toEqual([{ name: "Nord" }]);
  expect(workspace.name).toBe("Nord");
  // Le serveur accepte l'image au second essai : seul l'envoi de l'image repart.
  server.resetHandlers();
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Enregistrer" })).toBeEnabled());
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(patches).toEqual([{ name: "Nord" }]);
  expect(uploads).toHaveLength(1);
});

it("erreur reseau : message « Serveur injoignable », fenetre ouverte", async () => {
  server.use(http.patch("*/api/workspace", () => HttpResponse.error()));
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "Nord" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  expect(await within(dialog).findByRole("alert")).toHaveTextContent("Serveur injoignable. Réessayez.");
  expect(screen.getByRole("dialog", { name: "Modifier l'espace" })).toBeInTheDocument();
});

it("403 : refus de role et jeton CSRF expire ne donnent pas le meme message", async () => {
  patchReply = { status: 403, body: { error: { code: "csrf_invalid", message: "x" } } };
  mount();
  const dialog = await openEditor();
  fireEvent.change(within(dialog).getByLabelText("Nom de l'espace"), { target: { value: "Nord" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  const alert = await within(dialog).findByRole("alert");
  expect(alert).toHaveTextContent("Enregistrement impossible pour le moment. Réessayez.");
  expect(alert).not.toHaveTextContent(/administrateurs/);
  patchReply = { status: 403, body: { error: { code: "forbidden", message: "x" } } };
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(within(dialog).getByRole("alert")).toHaveTextContent("Seuls les administrateurs et le propriétaire peuvent modifier l'espace."));
});

it("sous 768 px : l'espace et son crayon sont dans la feuille « Plus »", async () => {
  setViewport(390);
  mount();
  fireEvent.click(await screen.findByRole("button", { name: "Plus" }));
  const sheet = await screen.findByRole("dialog", { name: "Plus de navigation" });
  const group = await within(sheet).findByRole("group", { name: "Espaces" });
  expect(within(group).getByText("8 membres")).toBeInTheDocument();
  fireEvent.click(within(group).getByRole("button", { name: "Modifier l'espace Acme" }));
  expect(await screen.findByRole("dialog", { name: "Modifier l'espace" })).toBeInTheDocument();
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Plus de navigation" })).toBeNull());
});
