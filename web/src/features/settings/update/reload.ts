/** Rechargement de la page (remplace dans les tests : jsdom ne recharge pas). */
export const page = {
  reload: () => window.location.reload(),
};
