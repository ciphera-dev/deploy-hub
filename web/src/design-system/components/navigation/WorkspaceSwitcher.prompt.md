Bordered org picker with green→blue gradient avatar and up/down chevrons.
```jsx
<WorkspaceSwitcher name="Ciphera"/>
```
Pass `logo` (e.g. the workspace logo) to replace the gradient dot; with `onClick` (or as a Radix `asChild` trigger) it opens the « Espaces » menu, otherwise it renders inactive (`aria-disabled`).
