Mono block on #050505 for install commands and build/runtime logs, with copy button; lines can carry timestamp + tone.
```jsx
<CodeBlock code="curl -fsSL https://get.ciphera.ch | sh"/>
<CodeBlock code={join} copyLabel="Copier la chaîne de jonction"/>  // several blocks in a row: name each copy button
<CodeBlock maxHeight={260} lines={[{time:'12:04:31',text:'Build réussi',tone:'ok'}]}/>
```
