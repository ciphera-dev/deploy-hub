import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Fragment, useEffect, useState, type CSSProperties } from "react";

import { composeAnalysisQueryKey, composeFilesQueryKey, composeServicesQueryKey, fetchComposeAnalysis, fetchComposeFiles, fetchComposeServices, fetchGithubBranches, fetchGithubRepos, GITHUB_REPOS_QUERY_KEY, githubBranchesQueryKey, type GithubRepo } from "@/features/connectors/api";
import { Badge, Button, Icon, Modal, RadioCard, Select, StatusDot, Switch, TextField, type IconName } from "@/design-system";

import { createDeployment, DEPLOYMENTS_QUERY_KEY, deploymentQueryKey, fetchDeployment, isActive, POLL_MS, type Deployment } from "@/features/deployments/api";
import { defaultServer, ServerField, useServerChoices } from "@/features/environments/ServerField";
import { gridCols } from "@/lib/responsive";

import { createProject, type Build, type NewProject, type Project } from "./api";
import { AdaptBox, buildArgConfirmations, BuildArgsBox, missingRequired, VariableFields, variablesToSend, type SecretMode, type VarInput } from "./ComposePlan";
import { updateServiceSecurity } from "./overview/api";
import { DeployProgress } from "./DeployProgress";
import { ScanField, type ScanStatus } from "./ScanField";
import { timeAgo } from "./format";

// Projects.jsx#NewProjectModal. Liste des depots : ceux de la GitHub App de
// l'instance (`/api/git/providers/github/repos`) ; sans App connectee (ou sans
// depot installe), saisie libre du depot. Retires de la maquette faute de
// backend en v0.1 : dossier racine, commandes Railpack, variables
// d'environnement, deploiement automatique et previews (aucun champ de l'API).
// Serveur de l'environnement production : choisi parmi les serveurs en ligne et
// non draines (les autres grises avec leur raison), le serveur local par defaut ;
// sans liste des serveurs, le champ est masque et le serveur choisit. La creation lance le premier deploiement (POST
// /api/projects/{id}/redeploy) et l'etape finale suit son avancement
// (DeployProgress, GET /api/deployments/{id} toutes les 3 s).
// Fournisseurs sans prise en charge : tuiles visibles mais desactivees, badge
// v0.2 (GitLab, Gitea, Bitbucket, URL Git + cle de deploiement, decision du
// 2026-11-23).
// Etape Configuration, GitHub App connectee : branche, fichier Compose et
// service expose choisis dans des listes lues en direct sur le depot
// (`/api/git/providers/github/branches|compose-files|compose-services`), le
// service recommande par le serveur preselectionne ; « Autre… » et les etats
// chargement / vide / erreur basculent sur la saisie libre.
// Analyse du fichier (`compose-analysis`) : ce que Ciphera va adapter, variables
// a renseigner (obligatoires d'abord ; creation bloquee tant qu'il en manque),
// port interne prerempli et domaine suggere. Le projet est cree avec ses
// variables (environnement production) et son port. Arguments de build
// (`build.args`) : origine de chaque valeur ; un argument qui vient d'une
// variable saisie comme secrete demande la case « Figer cette valeur secrete
// dans l'image » (decochee par defaut), envoyee en `build_arg_confirmations`.
// Secrets internes (C9) : « Projet neuf » (defaut) envoie `mode: generate` et le
// format propose par l'analyse, la valeur etant tiree par le serveur ;
// « Connecter a l'existant » ne genere rien. Choix modifiable par variable ; une
// variable « a fournir » n'est jamais generee ni preremplie.

/** Utilisateur proposé par « Exécuter sans root ». */
const NON_ROOT = "1000:1000";
const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-subtle)" };
const hair = "1px solid var(--border-default)";

type Provider = "github" | "gitlab" | "gitea" | "bitbucket" | "git" | "docker";
const PROVIDERS: Record<Provider, { icon: IconName; name: string; supported: boolean }> = {
  github: { icon: "GitBranch", name: "GitHub", supported: true },
  gitlab: { icon: "GitMerge", name: "GitLab", supported: false },
  gitea: { icon: "GitBranch", name: "Gitea", supported: false },
  bitbucket: { icon: "GitFork", name: "Bitbucket", supported: false },
  git: { icon: "Link", name: "URL Git", supported: false },
  docker: { icon: "Container", name: "Image Docker", supported: true },
};

const STEPS = ["Source", "Configuration", "Déploiement"];

/** Etat d'une liste de detection a partir de sa requete. */
function scanStatus(on: boolean, q: { isPending: boolean; isError: boolean; error: Error | null }, loading: string, empty: boolean, emptyMessage: string, truncated?: boolean): ScanStatus {
  if (!on) return { kind: "off" };
  if (q.isError) return { kind: "error", message: `${q.error?.message ?? "Détection impossible."} Saisissez la valeur à la main.` };
  if (q.isPending) return { kind: "loading", message: loading };
  if (empty) return { kind: "empty", message: emptyMessage };
  return { kind: "ready", note: truncated ? "Liste partielle : dépôt très volumineux. « Autre… » pour saisir une valeur." : undefined };
}

/** Pause de frappe avant de chercher les fichiers d'une branche saisie a la main. */
const BRANCH_TYPING_MS = 500;

/**
 * `value` apres `delay` ms sans changement (immediat si `delay` vaut 0), et de quoi
 * le prendre tout de suite (sortie du champ).
 */
function useSettled(value: string, delay: number): [string, () => void] {
  const [settled, setSettled] = useState(value);
  // Sans delai, la valeur suit directement (pas de retard au passage en saisie libre).
  if (delay === 0 && settled !== value) setSettled(value);
  useEffect(() => {
    if (delay === 0) return;
    const t = setTimeout(() => setSettled(value), delay);
    return () => clearTimeout(t);
  }, [value, delay]);
  return [delay === 0 ? value : settled, () => setSettled(value)];
}

function Stepper({ step }: { step: number }) {
  return (
    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: "8px 10px" }}>
      {STEPS.map((s, i) => (
        <Fragment key={s}>
          {i > 0 && <span style={{ width: 24, height: 1, background: "var(--border-strong)" }} />}
          <span style={{ display: "flex", alignItems: "center", gap: 8, font: "500 12px/1 var(--font-sans)", color: i <= step ? "var(--text-strong)" : "var(--text-faint)" }}>
            <span style={{ width: 18, height: 18, borderRadius: 99, display: "flex", alignItems: "center", justifyContent: "center", background: i < step ? "var(--surface-inverse)" : i === step ? "var(--surface-selected)" : "transparent", border: i > step ? "1px solid var(--border-strong)" : "none", color: i < step ? "var(--text-inverse)" : "inherit", fontSize: 10 }}>
              {i < step ? <Icon name="Check" size={11} /> : i + 1}
            </span>
            {s}
          </span>
        </Fragment>
      ))}
    </div>
  );
}

/** Nom de projet propose : dernier segment du depot ou de l'image, en minuscules sans tag. */
function suggestName(provider: Provider, input: string): string {
  const withoutTag = provider === "docker" ? input.trim().split("@")[0].replace(/:[^/]*$/, "") : input.trim().replace(/\.git$/, "").replace(/\/$/, "");
  const last = withoutTag.split("/").pop() ?? "";
  return last
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 63);
}

export interface NewProjectModalProps {
  onClose: () => void;
  /** « Ouvrir le projet » (etape finale) */
  onOpen: (projectId: string) => void;
  onCreated?: (project: Project) => void;
  /** Lien « Ouvrir le déploiement » du journal (étape finale) ; absent : lien normal vers la page. */
  onOpenDeployment?: (deploymentId: string) => void;
}

export function NewProjectModal({ onClose, onOpen, onCreated, onOpenDeployment }: NewProjectModalProps) {
  const [step, setStep] = useState(0);
  const [provider, setProvider] = useState<Provider>("github");
  const [source, setSource] = useState("");
  const [name, setName] = useState("");
  const [branch, setBranch] = useState("main");
  const [kind, setKind] = useState<Build["kind"]>("railpack");
  const [dockerfilePath, setDockerfilePath] = useState("Dockerfile");
  const [composePath, setComposePath] = useState("compose.yaml");
  const [composeService, setComposeService] = useState("");
  // Saisie libre choisie (« Autre… ») pour chaque liste de detection.
  const [branchManual, setBranchManual] = useState(false);
  const [pathManual, setPathManual] = useState(false);
  const [serviceManual, setServiceManual] = useState(false);
  const [pending, setPending] = useState(false);
  // Source image : exécuter sans root (uid 1000:1000). L'USER de l'image n'est pas lisible à la création : décoché par défaut.
  const [nonRoot, setNonRoot] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const servers = useServerChoices();
  const serverList = servers.data ?? null;
  const [serverId, setServerId] = useState("");
  const effServer = serverId || defaultServer(serverList);
  // Liste lue mais aucun serveur utilisable : ne pas laisser le serveur en choisir un en silence.
  const noServer = !!serverList && !effServer;
  const [created, setCreated] = useState<Project | null>(null);
  const [first, setFirst] = useState<Deployment | null>(null);
  const [launchError, setLaunchError] = useState<string | null>(null);
  const queryClient = useQueryClient();
  const isImage = provider === "docker";
  // `null` : GitHub non connecte (ou injoignable) -> saisie libre.
  const reposQuery = useQuery({ queryKey: GITHUB_REPOS_QUERY_KEY, queryFn: fetchGithubRepos, retry: false, staleTime: 60_000 });
  const repos = reposQuery.data ?? null;
  const owners = repos ? [...new Set(repos.map((r) => r.owner))] : [];
  const [owner, setOwner] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const currentOwner = owner ?? owners[0] ?? "";
  const shown = (repos ?? []).filter((r) => r.owner === currentOwner && r.full_name.toLowerCase().includes(q.trim().toLowerCase()));
  const progress = useQuery({ queryKey: deploymentQueryKey(first?.id ?? ""), queryFn: () => fetchDeployment(first!.id), enabled: !!first, refetchInterval: (q) => (q.state.data && !isActive(q.state.data) ? false : POLL_MS) });
  const live = progress.data ?? first;
  const picker = provider === "github" && repos !== null && repos.length > 0;

  // Detection en direct : seulement avec la GitHub App connectee.
  const repoName = source.trim();
  const scanOn = step === 1 && provider === "github" && repos !== null && repoName !== "";
  const branchesQuery = useQuery({ queryKey: githubBranchesQueryKey(repoName), queryFn: () => fetchGithubBranches(repoName), enabled: scanOn, retry: false, staleTime: 60_000 });
  const branchList = scanOn ? (branchesQuery.data?.branches ?? null) : null;
  const effBranch = branchList?.length && branchesQuery.data && !branchManual && !branchList.includes(branch) ? branchesQuery.data.default_branch : branch;
  const branchStatus = scanStatus(scanOn, branchesQuery, "Lecture des branches…", branchList?.length === 0, "Aucune branche trouvée : saisissez son nom.", branchesQuery.data?.truncated);

  // Branche tapee a la main : fichiers cherches apres une pause de frappe ou a la sortie du champ.
  const [scanBranch, settleBranch] = useSettled(effBranch.trim(), branchManual ? BRANCH_TYPING_MS : 0);
  const typing = scanBranch !== effBranch.trim();
  const filesOn = scanOn && kind === "compose" && scanBranch !== "";
  const filesQuery = useQuery({ queryKey: composeFilesQueryKey(repoName, scanBranch), queryFn: () => fetchComposeFiles(repoName, scanBranch), enabled: filesOn && !typing, retry: false, staleTime: 60_000 });
  const files = filesOn && !typing ? (filesQuery.data?.files ?? null) : null;
  const paths = files?.map((f) => f.path) ?? [];
  const effPath = files?.length && filesQuery.data && !pathManual && !paths.includes(composePath) ? (filesQuery.data.default_path ?? "") : composePath;
  const pathStatus = scanStatus(filesOn, typing ? { isPending: true, isError: false, error: null } : filesQuery, "Recherche des fichiers Compose…", files?.length === 0, "Aucun fichier Compose trouvé sur cette branche : saisissez son chemin.", filesQuery.data?.truncated);

  const servicesOn = filesOn && !typing && !pathManual && paths.includes(effPath);
  const servicesQuery = useQuery({ queryKey: composeServicesQueryKey(repoName, scanBranch, effPath), queryFn: () => fetchComposeServices(repoName, scanBranch, effPath), enabled: servicesOn, retry: false, staleTime: 60_000 });
  const services = servicesOn ? (servicesQuery.data?.services ?? null) : null;
  const effService = services?.length && servicesQuery.data && !serviceManual && !services.some((s) => s.name === composeService) ? (servicesQuery.data.recommended ?? "") : composeService;
  const serviceStatus = scanStatus(servicesOn, servicesQuery, "Lecture des services…", services?.length === 0, "Aucun service dans ce fichier : saisissez son nom.");

  // Analyse du fichier choisi : variables, adaptations, port et domaine.
  const analysisQuery = useQuery({ queryKey: composeAnalysisQueryKey(repoName, scanBranch, effPath), queryFn: () => fetchComposeAnalysis(repoName, scanBranch, effPath), enabled: servicesOn, retry: false, staleTime: 60_000 });
  const analysis = servicesOn && kind === "compose" ? (analysisQuery.data ?? null) : null;
  const [varInputs, setVarInputs] = useState<Record<string, VarInput>>({});
  const [argChecks, setArgChecks] = useState<Record<string, boolean>>({});
  // « Projet neuf » par défaut : les secrets internes sont générés par le serveur.
  const [secretMode, setSecretMode] = useState<SecretMode>("new");
  const changeSecretMode = (next: SecretMode) => {
    setSecretMode(next);
    // Le mode s'applique de nouveau à toutes les variables ; les saisies restent.
    setVarInputs((all) => Object.fromEntries(Object.entries(all).map(([k, v]) => [k, { value: v.value, secret: v.secret }])));
  };
  const missing = missingRequired(analysis, varInputs, secretMode);
  const candidate = analysis?.candidates.find((c) => c.service === effService.trim() && c.kind === "web");
  const [portInput, setPortInput] = useState<string | null>(null);
  const suggestedPort = candidate?.port ?? (analysis && effService.trim() === analysis.recommended ? analysis.recommended_port : null);
  const portText = kind === "compose" ? (portInput ?? (suggestedPort ? String(suggestedPort) : "")) : "";
  const port = portText.trim() === "" ? null : /^\d{1,5}$/.test(portText.trim()) && +portText >= 1 && +portText <= 65535 ? +portText : NaN;
  const portInvalid = Number.isNaN(port);
  const domain = candidate?.domain ?? (effService.trim() === analysis?.recommended ? analysis?.suggested_domain : null) ?? null;

  // Creation bloquee pendant l'analyse, et tant qu'une variable obligatoire manque.
  const analyzing = kind === "compose" && servicesOn && analysisQuery.isLoading;
  const blocked = !isImage && kind === "compose" && (analyzing || missing.length > 0 || portInvalid);

  const resetScan = () => {
    setBranchManual(false);
    setPathManual(false);
    setServiceManual(false);
  };

  const next = () => {
    setName(suggestName(provider, source));
    setError(null);
    resetScan();
    setStep(1);
  };

  const pick = (r: GithubRepo) => {
    setSource(r.full_name);
    setBranch(r.default_branch);
    resetScan();
    setName(suggestName("github", r.full_name));
    setError(null);
    setStep(1);
  };

  const submit = async () => {
    const build: Build = kind === "railpack" ? { kind } : kind === "dockerfile" ? { kind, path: dockerfilePath.trim() } : { kind, path: effPath.trim(), service: effService.trim() };
    const body: NewProject = isImage ? { name: name.trim(), source: { type: "image", image: source.trim() } } : { name: name.trim(), source: { type: "git", repository: source.trim(), branch: effBranch.trim() }, build };
    if (serverList && effServer) body.server_id = effServer;
    if (!isImage && kind === "compose") {
      if (typeof port === "number" && !Number.isNaN(port)) body.internal_port = port;
      const variables = variablesToSend(analysis, varInputs, secretMode);
      if (variables.length) body.variables = variables;
      const confirmations = buildArgConfirmations(analysis, varInputs, secretMode, argChecks);
      if (confirmations.length) body.build_arg_confirmations = confirmations;
    }
    setPending(true);
    setError(null);
    const result = await createProject(body);
    setPending(false);
    if (!result.ok) return setError(result.message);
    setCreated(result.project);
    onCreated?.(result.project);
    setStep(2);
    // Sans root : réglé avant le premier déploiement ; un refus laisse le projet créé, sans le lancer en root.
    const serviceId = result.project.services[0]?.id;
    if (isImage && nonRoot && !serviceId) return setLaunchError("Le réglage « sans root » n'a pas été enregistré : le projet n'a aucun service. Le projet est créé, aucun déploiement n'a démarré.");
    if (isImage && nonRoot && serviceId) {
      const security = await updateServiceSecurity(result.project.id, serviceId, { run_as: NON_ROOT, read_only_rootfs: false });
      if (!security.ok) return setLaunchError(`Le réglage « sans root » n'a pas été enregistré : ${security.message} Le projet est créé, aucun déploiement n'a démarré.`);
    }
    // Le premier deploiement part des la creation ; un refus laisse le projet cree.
    const launched = await createDeployment(result.project.id);
    if (launched.ok) {
      setFirst(launched.deployment);
      void queryClient.invalidateQueries({ queryKey: DEPLOYMENTS_QUERY_KEY });
    } else setLaunchError(launched.message);
  };

  const footer =
    step === 0 ? (
      <Button onClick={onClose}>Annuler</Button>
    ) : step === 1 ? (
      <>
        <Button onClick={() => setStep(0)} icon="ArrowLeft">
          Retour
        </Button>
        <Button variant="inverse" icon="Rocket" disabled={pending || !name.trim() || blocked || noServer} onClick={() => void submit()}>
          Créer le projet
        </Button>
      </>
    ) : (
      <>
        <Button onClick={onClose}>Fermer</Button>
        <Button variant="inverse" iconRight="ArrowRight" onClick={() => created && onOpen(created.id)}>
          Ouvrir le projet
        </Button>
      </>
    );

  return (
    <Modal title="Nouveau projet" description={<Stepper step={step} />} onClose={onClose} width={720} footer={footer}>
      <div style={{ maxHeight: "62vh", overflowY: "auto", display: "flex", flexDirection: "column", gap: 20, margin: "0 -2px", padding: "0 2px" }} className="ds-scroll-hidden">
        {step === 0 && (
          <>
            <div className="r-grid" style={{ ...gridCols("repeat(6,minmax(0,1fr))", { sm: "repeat(3,minmax(0,1fr))" }), gap: 6 }}>
              {(Object.entries(PROVIDERS) as [Provider, (typeof PROVIDERS)[Provider]][]).map(([k, v]) => (
                <button
                  key={k}
                  type="button"
                  disabled={!v.supported}
                  title={v.supported ? undefined : "Disponible en v0.2"}
                  onClick={() => {
                    setProvider(k);
                    setSource("");
                  }}
                  style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 8, padding: "14px 6px", borderRadius: "var(--radius-lg)", cursor: v.supported ? "pointer" : "not-allowed", opacity: v.supported ? 1 : 0.5, background: provider === k ? "var(--surface-selected)" : "var(--surface-control)", border: "1px solid " + (provider === k ? "var(--gray-500)" : "var(--border-strong)"), color: provider === k ? "var(--text-strong)" : "var(--text-muted)", font: "500 12px/1 var(--font-sans)" }}
                >
                  <Icon name={v.icon} size={18} />
                  {v.name}
                  {!v.supported && <Badge>v0.2</Badge>}
                </button>
              ))}
            </div>
            {picker && (
              <>
                <div style={{ display: "flex", gap: 8 }}>
                  {owners.length > 1 && <Select options={owners} value={currentOwner} onChange={setOwner} />}
                  <div style={{ display: "flex", alignItems: "center", gap: 8, height: 32, padding: "0 10px", flex: 1, borderRadius: "var(--radius-md)", border: "1px solid var(--border-strong)", background: "var(--surface-control)" }}>
                    <Icon name="Search" size={14} color="var(--text-subtle)" />
                    <input autoFocus value={q} onChange={(e) => setQ(e.target.value)} placeholder="Rechercher un dépôt…" aria-label="Rechercher un dépôt" style={{ flex: 1, background: "transparent", border: 0, outline: "none", color: "var(--text-strong)", font: "400 13px/1 var(--font-sans)" }} />
                  </div>
                </div>
                <div style={{ display: "flex", flexDirection: "column", border: "1px solid var(--border-default)", borderRadius: "var(--radius-lg)" }}>
                  {shown.map((r, i) => (
                    <div key={r.full_name} style={{ display: "flex", alignItems: "center", gap: 12, padding: "12px 14px", borderTop: i ? hair : "none" }}>
                      <Icon name="GitBranch" size={15} />
                      <span style={{ font: "500 13px/1 var(--font-sans)", color: "var(--text-strong)" }}>{r.full_name}</span>
                      {r.private && <Icon name="Lock" size={11} color="var(--text-faint)" aria-label="Privé" />}
                      <span style={lbl}>
                        {r.default_branch} · {r.updated_at ? timeAgo(r.updated_at) : "—"}
                      </span>
                      <span style={{ flex: 1 }} />
                      <Button size="sm" variant="filled" aria-label={"Importer " + r.full_name} onClick={() => pick(r)}>
                        Importer
                      </Button>
                    </div>
                  ))}
                  {!shown.length && <div style={{ padding: "20px 14px", ...lbl }}>Aucun dépôt trouvé.</div>}
                </div>
              </>
            )}
            {!picker && (
            <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
              <TextField
                label={isImage ? "Image" : "Dépôt GitHub"}
                mono
                value={source}
                onChange={setSource}
                placeholder={isImage ? "ghcr.io/org/app:latest" : "https://github.com/org/app ou org/app"}
                hint={isImage ? "Image publique d'un registre (ghcr.io, docker.io…)." : "Dépôt public. Connectez la GitHub App (Connecteurs) pour importer vos dépôts privés."}
              />
              <div>
                <Button variant="filled" iconRight="ArrowRight" disabled={!source.trim()} onClick={next}>
                  Continuer
                </Button>
              </div>
            </div>
            )}
          </>
        )}
        {step === 1 && (
          <>
            <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 12, padding: "12px 14px", borderRadius: "var(--radius-lg)", border: "1px solid var(--border-default)" }}>
              <Icon name={PROVIDERS[provider].icon} size={16} />
              <span style={{ font: "500 13px/1 var(--font-sans)", color: "var(--text-strong)", wordBreak: "break-all" }}>{source.trim()}</span>
              <span style={{ flex: 1 }} />
              {!isImage && (
                <ScanField
                  label="Branche"
                  status={branchStatus}
                  items={(branchList ?? []).map((b) => ({ value: b, badge: b === branchesQuery.data?.default_branch ? "Par défaut" : undefined }))}
                  value={effBranch}
                  onChange={setBranch}
                  manual={branchManual}
                  onManual={(m) => {
                    setBranch(effBranch);
                    setBranchManual(m);
                  }}
                  onBlur={settleBranch}
                  style={{ width: 240, maxWidth: "100%" }}
                />
              )}
            </div>
            <TextField label="Nom du projet" value={name} onChange={setName} hint="Minuscules, chiffres et tirets." />
            {serverList && <ServerField servers={serverList} value={effServer} onChange={setServerId} />}
            {isImage && <Switch label="Exécuter sans root (recommandé)" description="Le conteneur tourne sous l'utilisateur 1000:1000 au lieu de celui de l'image. Si l'image déclare déjà un USER non root, laissez décoché. Modifiable ensuite dans Sécurité." checked={nonRoot} onChange={setNonRoot} />}
            {!isImage && (
              <>
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  <span style={{ font: "400 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>Méthode de build</span>
                  <div className="r-grid" style={{ ...gridCols("repeat(3,minmax(0,1fr))"), gap: 8 }}>
                    <RadioCard icon="Package" title="Railpack" description="Détection auto" selected={kind === "railpack"} onClick={() => setKind("railpack")} />
                    <RadioCard icon="FileCode" title="Dockerfile" description="./Dockerfile" selected={kind === "dockerfile"} onClick={() => setKind("dockerfile")} />
                    <RadioCard icon="Boxes" title="Compose" description="compose.yaml" selected={kind === "compose"} onClick={() => setKind("compose")} />
                  </div>
                </div>
                {kind === "dockerfile" && <TextField label="Chemin du Dockerfile" mono value={dockerfilePath} onChange={setDockerfilePath} />}
                {kind === "compose" && (
                  <div style={{ display: "flex", flexWrap: "wrap", gap: 16, alignItems: "flex-start" }}>
                    <ScanField
                      label="Fichier Compose"
                      status={pathStatus}
                      items={(files ?? []).map((f) => ({ value: f.path, hint: f.kind === "override" ? "complément" : undefined }))}
                      value={effPath}
                      onChange={setComposePath}
                      manual={pathManual}
                      onManual={(m) => {
                        setComposePath(effPath);
                        setPathManual(m);
                      }}
                      placeholder="Choisir un fichier"
                      style={{ flex: "1 1 220px" }}
                    />
                    <ScanField
                      label="Service exposé"
                      status={serviceStatus}
                      items={(services ?? []).map((s) => ({ value: s.name, hint: s.hint, badge: s.recommended ? "Recommandé" : undefined }))}
                      value={effService}
                      onChange={setComposeService}
                      manual={serviceManual}
                      onManual={(m) => {
                        setComposeService(effService);
                        setServiceManual(m);
                      }}
                      placeholder="Choisir un service"
                      hint={filesOn ? "Nom du service qui reçoit le trafic HTTP." : undefined}
                      style={{ flex: "1 1 220px" }}
                    />
                  </div>
                )}
                {kind === "compose" && (
                  <div style={{ display: "flex", flexWrap: "wrap", gap: 16, alignItems: "flex-start" }}>
                    <TextField label="Port interne" mono value={portText} onChange={setPortInput} placeholder="3000" hint={portInvalid ? "Port entre 1 et 65535." : "Port écouté par le service exposé sur le réseau du projet."} style={{ flex: "0 1 160px", minWidth: 0 }} />
                    {domain && (
                      <div style={{ display: "flex", flexDirection: "column", gap: 8, flex: "1 1 200px", minWidth: 0 }}>
                        <span style={{ font: "400 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>Domaine suggéré</span>
                        <span style={{ font: "400 13px/36px var(--font-mono)", color: "var(--text-strong)", overflowWrap: "anywhere" }}>{domain}</span>
                        <span style={{ font: "400 11px/1.4 var(--font-sans)", color: "var(--text-faint)" }}>Lu dans le fichier ; à ajouter dans Domaines après la création.</span>
                      </div>
                    )}
                  </div>
                )}
                {kind === "compose" && servicesOn && analysisQuery.isError && <span style={lbl}>{`Analyse indisponible : ${analysisQuery.error.message}`}</span>}
                {analyzing && <span style={lbl}>Analyse du fichier…</span>}
                {analysis && <AdaptBox analysis={analysis} />}
                {analysis && <VariableFields analysis={analysis} inputs={varInputs} mode={secretMode} onMode={changeSecretMode} onChange={(k, next) => setVarInputs((all) => ({ ...all, [k]: next }))} />}
                {analysis && <BuildArgsBox analysis={analysis} inputs={varInputs} mode={secretMode} checked={argChecks} onCheck={(k, next) => setArgChecks((all) => ({ ...all, [k]: next }))} />}
                {kind === "compose" && missing.length > 0 && (
                  <div role="status" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", border: hair, font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
                    {`Variables obligatoires à renseigner : ${missing.join(", ")}.`}
                  </div>
                )}
              </>
            )}
            {error && (
              <div role="alert" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
                {error}
              </div>
            )}
          </>
        )}
        {step === 2 && created && !launchError && <DeployProgress deployment={live} subtitle={`${created.name} · ${isImage ? source.trim() : effBranch.trim()} · production`} onOpenDeployment={onOpenDeployment} />}
        {step === 2 && created && launchError && (
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              <span style={{ font: "500 16px/1.2 var(--font-sans)", color: "var(--text-strong)" }}>Projet créé</span>
              <span style={lbl}>{created.name} · environnement production. Le premier déploiement n'a pas pu être lancé : {launchError}</span>
            </div>
            <StatusDot status="off" label="Pas encore déployé" />
          </div>
        )}
      </div>
    </Modal>
  );
}
