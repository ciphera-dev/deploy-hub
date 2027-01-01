import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { setCsrfToken } from "@/lib/api/csrf";
import { MARIA_ID, MONGO_ID, MYSQL_ID, PG_ID, REDIS_ID, STAGING_PG_ID } from "@/mocks/fixtures/databases";

import { handlers, mount, openMenu, owner, resetState, row, state, toggle } from "./testkit";

const server = setupServer(...handlers);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  resetState();
});
afterEach(() => server.resetHandlers());

it("liste les bases avec moteur, serveur et stockage", async () => {
  mount();
  expect(await screen.findByRole("heading", { name: "Bases de données", level: 1 })).toBeInTheDocument();
  const pg = await row(PG_ID);
  expect(within(pg).getByText(/PostgreSQL 17/)).toBeInTheDocument();
  expect(within(pg).getByText("ciphera-web / production")).toBeInTheDocument();
  expect(within(pg).getByText("local")).toBeInTheDocument();
  expect(within(pg).getByText("128 Go")).toBeInTheDocument();
  expect(within(pg).getByText("64 % de 200 Go")).toBeInTheDocument();
  expect(within(pg).getByText("1 réplica")).toBeInTheDocument();
  const mysql = await row(MYSQL_ID);
  expect(within(mysql).getByText(/MySQL 8\.4/)).toBeInTheDocument();
  expect(within(mysql).getByText("non reliée")).toBeInTheDocument();
  expect(within(mysql).getByText("Mise à jour disponible")).toBeInTheDocument();
  // Redis à la place de CouchDB (D3) ; aucun logo CouchDB.
  expect(within(await row(REDIS_ID)).getByRole("img", { name: "Redis" })).toHaveAttribute("src", expect.stringMatching(/redis|svg/));
  expect(screen.queryByRole("img", { name: "CouchDB" })).toBeNull();
  // Sauvegardes et requêtes/s : pas encore disponibles (D14).
  expect(screen.getByText("Requêtes / s").closest(".db-tile")).toHaveTextContent("—");
  expect(screen.getAllByRole("listitem").filter((li) => li.dataset.testid?.startsWith("database-"))).toHaveLength(6);
});

it("filtre par moteur", async () => {
  mount();
  await row(PG_ID);
  const chips = screen.getByRole("group", { name: "Filtrer par moteur" });
  fireEvent.click(within(chips).getByRole("button", { name: /MongoDB/ }));
  expect(within(chips).getByRole("button", { name: /MongoDB/ })).toHaveAttribute("aria-pressed", "true");
  await waitFor(() => expect(screen.queryByTestId(`database-${PG_ID}`)).toBeNull());
  expect(screen.getByTestId(`database-${MONGO_ID}`)).toBeInTheDocument();
  expect(screen.queryByTestId(`database-${MARIA_ID}`)).toBeNull();
  fireEvent.click(within(chips).getByRole("button", { name: /PostgreSQL/ }));
  expect(screen.getByTestId(`database-${PG_ID}`)).toBeInTheDocument();
  expect(screen.getByTestId(`database-${STAGING_PG_ID}`)).toBeInTheDocument();
  expect(screen.queryByTestId(`database-${MONGO_ID}`)).toBeNull();
  // Recherche par nom, par-dessus le filtre.
  fireEvent.change(screen.getByRole("searchbox", { name: "Rechercher une base" }), { target: { value: "staging" } });
  expect(screen.queryByTestId(`database-${PG_ID}`)).toBeNull();
  fireEvent.click(within(chips).getByRole("button", { name: /Toutes/ }));
  fireEvent.change(screen.getByRole("searchbox", { name: "Rechercher une base" }), { target: { value: "" } });
  expect(screen.getByTestId(`database-${MONGO_ID}`)).toBeInTheDocument();
});

it("un lecteur ne voit ni créer ni actions", async () => {
  state.me = { ...owner, role: "viewer" };
  mount();
  await toggle(PG_ID);
  const pg = await row(PG_ID);
  await within(pg).findByRole("region", { name: "Connexion" });
  expect(screen.queryByRole("button", { name: "Nouvelle base" })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Actions sur/ })).toBeNull();
  for (const name of ["Afficher le mot de passe", "Régénérer le mot de passe", "Ajouter un réplica", "Retirer un réplica", "Délier", "Mettre à jour"]) expect(within(pg).queryByRole("button", { name })).toBeNull();
  // La connexion reste lisible, mot de passe masqué.
  expect(within(pg).getByTestId("connection-text")).toHaveTextContent("••••••••");
  expect(within(pg).getByRole("button", { name: "Copier" })).toBeInTheDocument();
});

it("ops ne voit pas Relier", async () => {
  state.me = { ...owner, role: "ops" };
  mount();
  const menu = await openMenu(MYSQL_ID, "auth");
  expect(within(menu).getByRole("menuitem", { name: "Redémarrer" })).toBeInTheDocument();
  expect(within(menu).getByRole("menuitem", { name: "Augmenter le stockage" })).toBeInTheDocument();
  expect(within(menu).queryByRole("menuitem", { name: "Relier à un projet" })).toBeNull();
  expect(within(menu).queryByRole("menuitem", { name: "Supprimer" })).toBeNull();
  fireEvent.keyDown(menu, { key: "Escape" });
  await toggle(PG_ID);
  const pg = await row(PG_ID);
  await within(pg).findByRole("region", { name: "Connexion" });
  // Ops révèle et tourne le mot de passe (D1), mais ne relie ni ne délie.
  expect(within(pg).getByRole("button", { name: "Afficher le mot de passe" })).toBeInTheDocument();
  expect(within(pg).getByRole("button", { name: "Régénérer le mot de passe" })).toBeInTheDocument();
  expect(within(pg).queryByRole("button", { name: "Délier" })).toBeNull();
  expect(within(pg).queryByRole("button", { name: "Relier à un projet" })).toBeNull();
  expect(screen.getByRole("button", { name: "Nouvelle base" })).toBeInTheDocument();
});

it("stockage presque plein signalé", async () => {
  mount();
  const staging = await row(STAGING_PG_ID);
  expect(within(staging).getByText(/stockage presque plein/)).toBeInTheDocument();
  expect(within(staging).getByText("88 % de 20 Go")).toBeInTheDocument();
  expect(staging.querySelector(".db-bar")).toHaveAttribute("data-level", "full");
  // Entre 70 et 85 % : barre ambrée, sans avertissement.
  const pg = await row(PG_ID);
  expect(pg.querySelector(".db-bar")).toHaveAttribute("data-level", "ok");
  expect(within(pg).queryByText(/stockage presque plein/)).toBeNull();
  expect(screen.getByRole("region", { name: "Résumé des bases" })).toHaveTextContent("1 presque pleine");
});

it("connexions sans plafond pour MongoDB", async () => {
  mount();
  expect(within(await row(MONGO_ID)).getByTestId("connections")).toHaveTextContent(/^24$/);
  expect(within(await row(PG_ID)).getByTestId("connections")).toHaveTextContent("42 / 100");
  expect(within(await row(MYSQL_ID)).getByTestId("connections")).toHaveTextContent("61 / 151");
});

it("lien « Fournie par la base » : ?open= déplie la base visée", async () => {
  mount(`/databases?open=${REDIS_ID}`);
  const redis = await row(REDIS_ID);
  await waitFor(() => expect(redis).toHaveAttribute("data-open", "true"));
  expect(await within(redis).findByRole("region", { name: "Connexion" })).toBeInTheDocument();
  expect(await row(PG_ID)).toHaveAttribute("data-open", "false");
});

it("?open= invalide : rien n'est déplié", async () => {
  mount("/databases?open=pas-un-identifiant");
  const pg = await row(PG_ID);
  expect(pg).toHaveAttribute("data-open", "false");
  expect(within(pg).queryByRole("region", { name: "Connexion" })).toBeNull();
});
