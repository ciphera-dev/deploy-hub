import { useId, useState } from "react";

import { Button, Icon, Modal, TextField } from "@/design-system";
import { FormError } from "@/features/auth/ui";
import { useStepUp } from "@/features/settings/StepUpModal";

import { useDeleteDatabase, type DatabaseView } from "./api";

// Suppression d'une base (administration, D1) : nom exact, contrôlé avant le mot de passe par
// l'API (`422 confirm_name_mismatch`), puis confirmation renforcée. Aucune sauvegarde n'existe
// avant la tranche 4 : la fenêtre le dit (D10).

export function DeleteDatabaseModal({ database: d, onClose, onDone }: { database: DatabaseView; onClose: () => void; onDone: () => void }) {
  const remove = useDeleteDatabase(d.id);
  const errorId = useId();
  const stepUp = useStepUp();
  const [confirm, setConfirm] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const exact = confirm === d.name;
  const ready = exact && stepUp.ready && !busy;

  const go = async () => {
    if (!ready) return;
    setBusy(true);
    const result = await remove(confirm, stepUp.value());
    setBusy(false);
    if (!result.ok) {
      setErr(result.message);
      stepUp.refused(result);
      return;
    }
    onDone();
  };

  return (
    <Modal
      title={`Supprimer ${d.name} ?`}
      description="La base, son volume et ses réplicas sont supprimés sur le serveur. L'environnement relié perd l'accès à la base immédiatement."
      width={480}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="danger" icon={busy ? "Loader" : "Trash"} disabled={!ready} onClick={() => void go()}>
            Supprimer
          </Button>
        </>
      }
    >
      <div className="db-form">
        <p className="db-alert">
          <Icon name="TriangleExclamationPoint" size={14} color="var(--db-warn)" />
          Les données sont effacées définitivement ; aucune sauvegarde n'existe encore.
        </p>
        <TextField label={`Saisissez ${d.name} pour confirmer`} mono autoComplete="off" ariaDescribedBy={errorId} value={confirm} onChange={(v) => { setConfirm(v); setErr(""); }} />
        <p id={errorId} className="db-error db-live" aria-live="polite">
          {confirm && !exact ? "Le nom ne correspond pas." : ""}
        </p>
        {stepUp.fields(() => setErr(""))}
        {err && <FormError>{err}</FormError>}
      </div>
    </Modal>
  );
}
