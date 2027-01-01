import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { setCsrfToken } from "@/lib/api/csrf";
import { PG_ID } from "@/mocks/fixtures/databases";
import { PROJECT_SUMMARIES } from "@/mocks/fixtures/projects";
import { LOCAL_SERVER_ID } from "@/mocks/fixtures/servers";

import { handlers, mount, owner, resetState, row, state } from "./testkit";

const server = setupServer(...handlers);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  resetState();
});
afterEach(() => server.resetHandlers());

async function openModal() {
  mount();
  await row(PG_ID);
  fireEvent.click(screen.getByRole("button", { name: "Nouvelle base" }));
  return screen.findByRole("dialog", { name: "Nouvelle base de données" });
}

const nameField = (dialog: HTMLElement) => within(dialog).getByRole("textbox", { name: "Nom" });

/** Ouvre une liste déroulante et choisit une option. */
async function pick(dialog: HTMLElement, field: string, option: string | RegExp) {
  const trigger = await within(dialog).findByRole("combobox", { name: field });
  await waitFor(() => expect(trigger).toBeEnabled());
  fireEvent.keyDown(trigger, { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: option }));
}

it("nouvelle base : nom réservé refusé et version suivant le moteur", async () => {
  const dialog = await openModal();
  const create = within(dialog).getByRole("button", { name: "Créer la base" });
  fireEvent.change(nameField(dialog), { target: { value: "postgres" } });
  expect(within(dialog).getByText("« postgres » est un nom réservé par les moteurs de bases de données.")).toBeInTheDocument();
  expect(create).toBeDisabled();
  fireEvent.change(nameField(dialog), { target: { value: "pg-main" } });
  expect(within(dialog).getByText(/commencent par « ciphera » ou « pg- » sont réservés/)).toBeInTheDocument();
  fireEvent.change(nameField(dialog), { target: { value: "prod-main" } });
  expect(within(dialog).getByText("Une base porte déjà ce nom.")).toBeInTheDocument();
  fireEvent.change(nameField(dialog), { target: { value: "shop-r1" } });
  expect(within(dialog).getByText(/réservés aux réplicas/)).toBeInTheDocument();
  expect(create).toBeDisabled();
  fireEvent.change(nameField(dialog), { target: { value: "shop-rx1" } });
  expect(within(dialog).queryByText(/réservé|invalide|déjà/)).toBeNull();
  fireEvent.change(nameField(dialog), { target: { value: "ma--base" } });
  expect(within(dialog).getByText(/^Nom invalide/)).toBeInTheDocument();
  expect(create).toBeDisabled();
  fireEvent.change(nameField(dialog), { target: { value: "ventes" } });
  expect(within(dialog).queryByText(/réservé|invalide|déjà/)).toBeNull();

  // Version : la plus récente du moteur, puis celles du moteur choisi.
  const version = await within(dialog).findByRole("combobox", { name: "Version" });
  await waitFor(() => expect(version).toHaveTextContent("17"));
  fireEvent.click(within(dialog).getByRole("button", { name: /MariaDB/ }));
  await waitFor(() => expect(version).toHaveTextContent("11.4"));
  fireEvent.keyDown(version, { key: "Enter" });
  expect(await screen.findByRole("option", { name: "10.11" })).toBeInTheDocument();
  expect(screen.queryByRole("option", { name: "17" })).toBeNull();
  fireEvent.click(screen.getByRole("option", { name: "10.11" }));
  await waitFor(() => expect(version).toHaveTextContent("10.11"));
  fireEvent.click(within(dialog).getByRole("button", { name: /Redis/ }));
  await waitFor(() => expect(version).toHaveTextContent("8"));

  await waitFor(() => expect(create).toBeEnabled());
  fireEvent.click(create);
  await waitFor(() => expect(state.sent[0]?.body).toEqual({ engine: "redis", version: "8", name: "ventes", server_id: LOCAL_SERVER_ID, storage_gb: 20 }));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Nouvelle base de données" })).toBeNull());
});

it("serveur en drainage grisé avec la raison", async () => {
  const dialog = await openModal();
  const field = await within(dialog).findByRole("combobox", { name: "Serveur" });
  // Raisons lisibles sans ouvrir la liste (description du champ).
  await waitFor(() => expect(field.getAttribute("aria-describedby")).toBeTruthy());
  const note = document.getElementById(field.getAttribute("aria-describedby")!)!;
  expect(note).toHaveTextContent("srv-ams-02 : en drainage, ne reçoit plus de nouvelle base");
  expect(note).toHaveTextContent("srv-fra-01 : agent à mettre à jour pour les bases managées");
  expect(note).toHaveTextContent("srv-iad-01 : agent jamais connecté");
  fireEvent.keyDown(field, { key: "Enter" });
  const draining = await screen.findByRole("option", { name: /srv-ams-02/ });
  expect(draining).toHaveAttribute("aria-disabled", "true");
  expect(draining).toHaveTextContent("En drainage");
  expect(screen.getByRole("option", { name: /srv-fra-01/ })).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("option", { name: /^local/ })).not.toHaveAttribute("aria-disabled", "true");
});

it("la variable injectée est annoncée sous la fenêtre", async () => {
  const dialog = await openModal();
  expect(within(dialog).getByText(/Aucune variable n'est ajoutée/)).toBeInTheDocument();
  await pick(dialog, "Projet", "ciphera-web");
  // Environnements d'un autre serveur : grisés, avec la raison.
  const envField = await within(dialog).findByRole("combobox", { name: "Environnement" });
  await waitFor(() => expect(envField.getAttribute("aria-describedby")).toBeTruthy());
  expect(document.getElementById(envField.getAttribute("aria-describedby")!)).toHaveTextContent("staging : sur srv-fra-01, pas sur le serveur de la base");
  await pick(dialog, "Environnement", /^production/);
  expect(await within(dialog).findByText(/sera ajoutée à ciphera-web \/ production/)).toHaveTextContent("La variable DATABASE_URL sera ajoutée à ciphera-web / production.");
  fireEvent.click(within(dialog).getByRole("button", { name: /Redis/ }));
  expect(within(dialog).getByText(/sera ajoutée à/)).toHaveTextContent("La variable REDIS_URL sera ajoutée à ciphera-web / production.");
  fireEvent.change(nameField(dialog), { target: { value: "sessions" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer la base" }));
  await waitFor(() => expect(state.sent[0]?.body).toMatchObject({ name: "sessions", engine: "redis", link: { project_id: PROJECT_SUMMARIES[0]!.id, environment: "production" } }));
});

it("ops ne choisit pas de projet à la création", async () => {
  state.me = { ...owner, role: "ops" };
  const dialog = await openModal();
  await within(dialog).findByRole("combobox", { name: "Serveur" });
  expect(within(dialog).queryByRole("combobox", { name: "Projet" })).toBeNull();
});
