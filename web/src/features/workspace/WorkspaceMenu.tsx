import { useQuery } from "@tanstack/react-query";
import { Popover } from "radix-ui";
import { useId, useState, type Ref } from "react";

import { Icon, WorkspaceSwitcher } from "@/design-system";

import { fetchWorkspace, WORKSPACE_QUERY_KEY, type Workspace } from "./api";
import { WorkspaceLogo } from "./WorkspaceLogo";

/** Espace courant (GET /api/workspace, session ouverte seulement) ; `null` tant qu'il est inconnu ou en cas d'echec. */
export function useWorkspace(enabled = true): Workspace | null {
  const q = useQuery({ queryKey: WORKSPACE_QUERY_KEY, queryFn: fetchWorkspace, staleTime: 60_000, enabled });
  return q.data ?? null;
}

function members(n: number): string {
  return `${n} membre${n > 1 ? "s" : ""}`;
}

export interface WorkspaceListProps {
  workspace: Workspace;
  /** crayon de la ligne (administrateur ou proprietaire seulement) */
  onEdit?: () => void;
}

/**
 * Contenu du menu « Espaces » (maquette Workspace.jsx) : titre, une ligne par espace (logo,
 * nom, membres, crayon, coche sur l'espace courant). Une instance Ciphera porte une seule
 * organisation : une seule ligne, et pas d'entree « Créer un espace entreprise ».
 */
export function WorkspaceList({ workspace, onEdit }: WorkspaceListProps) {
  const titleId = useId();
  return (
    <div className="ws-menu__list" role="group" aria-labelledby={titleId}>
      <div className="ws-menu__title" id={titleId}>
        Espaces
      </div>
      <div className="ws-menu__row" aria-current="true">
        <WorkspaceLogo name={workspace.name} src={workspace.avatar_url} color={workspace.avatar_color} size={28} />
        <span className="ws-menu__text">
          <span className="ws-menu__name">{workspace.name}</span>
          <span className="ws-menu__meta">{members(workspace.members)}</span>
        </span>
        {onEdit && (
          <button type="button" className="ws-menu__edit" aria-label={`Modifier l'espace ${workspace.name}`} title="Modifier" onClick={onEdit}>
            <Icon name="Pencil" size={13} />
          </button>
        )}
        <Icon name="Check" size={14} color="var(--text-strong)" />
        <span className="sr-only">Espace courant</span>
      </div>
    </div>
  );
}

export interface WorkspaceMenuProps {
  workspace: Workspace | null;
  collapsed?: boolean;
  mobile?: boolean;
  /** ouvre la fenetre « Modifier l'espace » */
  onEdit: () => void;
  triggerRef?: Ref<HTMLButtonElement>;
}

/** Pilule de l'en-tete et son menu « Espaces ». Sans donnees : pilule inactive (comme avant). */
export function WorkspaceMenu({ workspace, collapsed = false, mobile = false, onEdit, triggerRef }: WorkspaceMenuProps) {
  const [open, setOpen] = useState(false);
  const style = mobile ? { height: 40 } : undefined;
  if (!workspace) return <WorkspaceSwitcher collapsed={collapsed} style={style} />;
  const logo = <WorkspaceLogo name={workspace.name} src={workspace.avatar_url} color={workspace.avatar_color} size={18} />;
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger asChild>
        <WorkspaceSwitcher ref={triggerRef} name={workspace.name} logo={logo} collapsed={collapsed} style={style} />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content className="ws-menu" side="bottom" align="start" sideOffset={6} aria-label="Espaces">
          <WorkspaceList
            workspace={workspace}
            onEdit={
              workspace.can_edit
                ? () => {
                    setOpen(false);
                    onEdit();
                  }
                : undefined
            }
          />
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
