36px dark input with grey label above and faint hint below.
```jsx
<TextField label="Nom du projet" placeholder="mon-app"/>
<TextField label="Dépôt" mono defaultValue="github.com/ciphera/web"/>
```

`ariaDescribedBy` : ids d'éléments qui décrivent aussi le champ (un message d'erreur dans une région `aria-live`), ajoutés à l'indication `hint`.
