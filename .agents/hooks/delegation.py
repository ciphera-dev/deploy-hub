"""Décision de délégation : le modèle d'un sous-agent est-il proportionné à sa tâche ?

Module pur (stdlib uniquement), chargé par chemin à côté de memory_hook.py. Aucune lecture de fichier dans
`decide` : la configuration et les modèles des agents sont lus en amont. DEFAULTS reprend à l'identique
`references/delegation.json` de la skill (un test vérifie l'égalité).
"""
import copy
import json
import re
import unicodedata
from pathlib import Path

DEFAULTS = {
    "version": 1,
    "mode": "bloquer",
    "modeles": {
        "recherche": "haiku",
        "execution": "sonnet",
        "relecture": "opus",
        "conception": "opus"
    },
    "chers": [
        "opus",
        "fable"
    ],
    "sur_demande": [
        "fable"
    ],
    "agents_lecture": [
        "Explore",
        "web-fetch",
        "claude-code-guide",
        "kosmos-chercheur"
    ],
    "agents_modele_propre": [
        "Explore",
        "Plan",
        "fork"
    ],
    "mots_recherche": [
        "cherche",
        "chercher",
        "recherche",
        "rechercher",
        "trouve",
        "trouver",
        "lis",
        "lire",
        "liste",
        "lister",
        "resume",
        "resumer",
        "explore",
        "explorer",
        "inventaire",
        "search",
        "find",
        "look up",
        "read",
        "fetch",
        "summarize",
        "list"
    ],
    "mots_action": [
        "implemente",
        "implementer",
        "corrige",
        "corriger",
        "ecris",
        "ecrire",
        "modifie",
        "modifier",
        "refactor",
        "ajoute",
        "ajouter",
        "cree",
        "creer",
        "implement",
        "fix",
        "write",
        "edit",
        "build",
        "apply",
        "add",
        "create",
        "update",
        "remove",
        "delete",
        "rename",
        "debug",
        "refactorise",
        "migrate",
        "test",
        "run",
        "mets a jour",
        "redige",
        "genere",
        "supprime",
        "remplace",
        "renomme",
        "debogue",
        "teste",
        "execute",
        "lance",
        "installe",
        "implementation",
        "correction",
        "creation",
        "modification"
    ],
    "mots_jugement": [
        "relis",
        "relire",
        "relecture",
        "revue",
        "audite",
        "auditer",
        "juge",
        "juger",
        "review",
        "audit",
        "conformite",
        "verify",
        "check",
        "analyse",
        "analyses",
        "analyser",
        "analysez",
        "analyze",
        "explique",
        "expliquer",
        "explain",
        "pourquoi",
        "why",
        "investigate",
        "enquete",
        "diagnostique",
        "diagnose",
        "compare",
        "evalue",
        "evaluate",
        "root cause",
        "cause racine"
    ],
    "levee": [
        "utilise fable",
        "use fable",
        "avec fable",
        "with fable",
        "utilise opus",
        "use opus",
        "avec opus",
        "with opus"
    ],
    "mots_conception": [
        "concois",
        "concevoir",
        "conception",
        "architecture",
        "architecte",
        "planifie",
        "planifier",
        "design the",
        "design an"
    ]
}


MODES = ("bloquer", "prevenir", "off")
BUILTIN = ("general-purpose", "Explore", "Plan", "fork")
KINDS = ("recherche", "execution", "relecture", "conception")
WORD_KEYS = ("chers", "sur_demande", "agents_lecture", "agents_modele_propre", "mots_recherche", "mots_action",
             "mots_jugement", "mots_conception", "levee")


def _norm(text):
    """Minuscules, sans accents, espaces simples."""
    if not isinstance(text, str):
        return ""
    text = unicodedata.normalize("NFKD", text.lower())
    text = "".join(c for c in text if not unicodedata.combining(c))
    return " ".join(text.split())


def _has_word(text, words):
    return next((w for w in words if re.search(r"(?<!\w)" + re.escape(_norm(w)) + r"(?!\w)", text)), None)


def load_config(root):
    """Valeurs par défaut + surcharges de `<root>/.agents/delegation.json`. Retourne (config, problèmes)."""
    cfg = copy.deepcopy(DEFAULTS)
    problems = []
    path = Path(root) / ".agents" / "delegation.json"
    if not path.is_file():
        return cfg, problems
    try:
        user = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(user, dict):
            raise ValueError("le fichier doit contenir un objet JSON")
    except (OSError, ValueError) as e:
        return cfg, ["%s illisible (%s) : valeurs par défaut utilisées." % (path.name, e)]
    mode = user.get("mode")
    if mode is not None:
        if mode in MODES:
            cfg["mode"] = mode
        else:
            problems.append("mode inconnu %r : « %s » conservé (valeurs permises : %s)." % (mode, cfg["mode"], ", ".join(MODES)))
    if isinstance(user.get("modeles"), dict):
        for k, v in user["modeles"].items():
            if isinstance(v, str) and v.strip():
                cfg["modeles"][k] = v.strip()
    for k in WORD_KEYS:
        extra = user.get(k)
        if isinstance(extra, list):
            for w in extra:
                if isinstance(w, str) and w.strip() and w not in cfg[k]:
                    cfg[k].append(w)
    return cfg, problems


def _frontmatter_model(text):
    lines = text.lstrip("\ufeff").splitlines()
    if not lines or lines[0].strip() != "---":
        return None, None
    name = model = None
    for line in lines[1:]:
        if line.strip() == "---":
            break
        m = re.match(r"\s*(name|model)\s*:\s*(.*?)\s*$", line)
        if m:
            val = m.group(2).strip("\"'")
            if m.group(1) == "name":
                name = val
            else:
                model = val
    return name, model


def agent_models(root, config_home):
    """{type d'agent: modèle ou None (inherit / absent)} ; le projet l'emporte sur le dossier utilisateur."""
    found = {}
    for base in (Path(config_home) / "agents", Path(root) / ".claude" / "agents"):
        try:
            files = sorted(base.glob("*.md"))
        except OSError:
            continue
        for f in files:
            try:
                name, model = _frontmatter_model(f.read_text(encoding="utf-8"))
            except (OSError, UnicodeDecodeError):
                continue
            model = None if not model or model.lower() == "inherit" else model
            found[name or f.stem] = model
    return found


# Balises que Claude Code ajoute lui-même comme tours « utilisateur » : ce n'est pas une demande de l'utilisateur.
INJECTED_PREFIXES = ("<system-reminder>", "<command-", "<local-command-", "<task-notification>",
                     "<user-prompt-submit-hook>", "<bash-input>", "<bash-stdout>", "<bash-stderr>")


def _injected(text):
    return text.lstrip().startswith(INJECTED_PREFIXES)


def _user_text(entry):
    if not isinstance(entry, dict) or entry.get("isMeta") or entry.get("isCompactSummary"):
        return None
    msg = entry.get("message")
    if entry.get("type") != "user" and not (isinstance(msg, dict) and msg.get("role") == "user"):
        return None
    content = msg.get("content") if isinstance(msg, dict) else entry.get("content")
    if isinstance(content, str):
        return None if _injected(content) else content
    if isinstance(content, list):
        if any(isinstance(b, dict) and b.get("type") == "tool_result" for b in content):
            return None
        parts = [b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text"
                 and isinstance(b.get("text"), str) and not _injected(b["text"])]
        return "\n".join(p for p in parts if isinstance(p, str)) if parts else None
    return None


def last_user_text(transcript_path, max_bytes=262144):
    """Texte du dernier message utilisateur (hors résultats d'outils), lu dans la fin du fichier."""
    try:
        with open(transcript_path, "rb") as fh:
            fh.seek(0, 2)
            size = fh.tell()
            fh.seek(max(0, size - max_bytes))
            data = fh.read()
        for raw in reversed(data.split(b"\n")):
            raw = raw.strip()
            if not raw:
                continue
            try:
                entry = json.loads(raw.decode("utf-8"))
            except (ValueError, UnicodeDecodeError):
                continue
            text = _user_text(entry)
            if text:
                return text
    except Exception:
        pass
    return ""


def _kind_of(text, cfg, search):
    """Genre deviné dans `text` : relecture > execution > conception, puis (si `search`) recherche ; None sinon."""
    if _has_word(text, cfg.get("mots_jugement", ())):
        return "relecture"
    if _has_word(text, cfg.get("mots_action", ())):
        return "execution"
    if _has_word(text, cfg.get("mots_conception", ())):
        return "conception"
    if search and _has_word(text, cfg.get("mots_recherche", ())):
        return "recherche"
    return None


def task_kind(subagent_type, description, prompt, cfg):
    """recherche | execution | relecture | conception, d'après le type d'agent, la description, puis le début du prompt.

    « recherche » ne se déduit que du type d'agent et de la description (ou du prompt si la description manque) :
    un long prompt qui dit « lis », « explore » ou « inventaire » n'en fait pas une simple recherche."""
    if isinstance(subagent_type, str) and subagent_type in cfg.get("agents_lecture", ()):
        return "recherche"
    desc = _norm(description)
    head = _norm(prompt[:600]) if isinstance(prompt, str) else ""
    return (_kind_of(desc, cfg, True) or _kind_of(head, cfg, not desc) or "execution")


def _levee(user_text, model, cfg):
    text = _norm(user_text)
    return any(_norm(e) in text and model in _norm(e) for e in cfg.get("levee", ()))


def _result(cfg, reason, kind, suggested):
    return {"action": "warn" if cfg.get("mode") == "prevenir" else "deny", "reason": reason, "kind": kind,
            "suggested": suggested}


def _how(cfg):
    return ("Pour changer le comportement : mode « prevenir » (avertir sans bloquer) ou « off » dans "
            ".agents/delegation.json (clé \"mode\", actuellement « %s »)." % cfg.get("mode"))


def decide(tool_input, user_text, cfg, models):
    """None : laisser passer. Sinon {action: deny|warn, reason, kind, suggested}."""
    if cfg.get("mode") == "off" or not isinstance(tool_input, dict):
        return None
    stype = tool_input.get("subagent_type")
    stype = stype if isinstance(stype, str) and stype else "general-purpose"
    model = tool_input.get("model")
    if model is not None and not isinstance(model, str):
        return None
    model = _norm(model) if isinstance(model, str) else ""
    desc, prompt = tool_input.get("description"), tool_input.get("prompt")
    if stype == "fork" or (not model and stype in cfg.get("agents_modele_propre", ())):
        return None
    if not model and models.get(stype) is not None:
        return None
    kind = task_kind(stype, desc, prompt, cfg)
    suggested = cfg.get("modeles", {}).get(kind) or "sonnet"
    if not model:
        if stype == "general-purpose" or stype in models:
            reason = (
                "Délégation sans modèle : pour le sous-agent « %s », le modèle n'est pas choisi explicitement "
                "(il peut tomber sur le plus cher). Tâche devinée : %s. Relancer avec model: \"%s\". "
                % (stype, kind, suggested))
            if kind == "recherche":
                reason += "Pour une simple recherche, l'agent kosmos-chercheur (haiku) convient aussi. "
            return _result(cfg, reason + _how(cfg), kind, suggested)
        return None
    if any(c in model for c in cfg.get("chers", ())) and kind == "recherche":
        named = next((c for c in cfg.get("chers", ()) if c in model), model)
        if not _levee(user_text, named, cfg):
            reason = (
                "Modèle %s demandé pour une recherche (tâche devinée : recherche) : disproportionné. "
                "Relancer avec model: \"%s\". Si c'est voulu, l'utilisateur peut écrire « utilise %s » dans son message. "
                % (named, suggested, named))
            return _result(cfg, reason + _how(cfg), kind, suggested)
        return None
    for rare in cfg.get("sur_demande", ()):
        if rare in model and not _levee(user_text, rare, cfg):
            reason = (
                "Le modèle %s est réservé aux demandes explicites (tâche devinée : %s). "
                "Relancer avec model: \"%s\", ou demander à l'utilisateur d'écrire « utilise %s ». "
                % (rare, kind, suggested, rare))
            return _result(cfg, reason + _how(cfg), kind, suggested)
    return None
