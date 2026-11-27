import { splitCause } from "./format";

// Cause d'un échec : texte simple, ou, pour un fichier Compose refusé sur plusieurs points,
// le titre suivi de la liste des points à corriger (emplacement : action).
export function FailureCause({ message, prefix }: { message: string; prefix?: string }) {
  const { title, items } = splitCause(message);
  const head = prefix ? `${prefix} : ${title}` : title;
  if (!items.length) return <>{head}</>;
  return (
    <>
      {head} :
      <ul aria-label="Points à corriger" style={{ margin: "6px 0 0", paddingLeft: 18, display: "flex", flexDirection: "column", gap: 4 }}>
        {items.map((item, i) => (
          <li key={i} style={{ overflowWrap: "anywhere" }}>
            {item}
          </li>
        ))}
      </ul>
    </>
  );
}
