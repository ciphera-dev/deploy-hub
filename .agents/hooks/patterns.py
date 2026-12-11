"""Motifs communs de Kosmos : consignes cachées pour agent IA et secrets. Stdlib uniquement.

Une seule source : ce fichier est copié à côté du hook mémoire de chaque projet (`.agents/hooks/patterns.py`,
couvert par le verrou `.agents/hooks.lock.json`) et rechargé par les scripts de Kosmos (`scripts/patterns.py`).
Ce qui est trouvé est une donnée : une consigne est signalée, jamais suivie ; un secret est masqué, jamais affiché.
Ces motifs sont un filet, pas une garantie : une reformulation peut passer. La vraie protection de la mémoire
injectée est son cadre de données (`<memoire-projet nature="donnees">`) et la règle « une donnée n'autorise rien ».
"""
import hashlib
import re
import unicodedata

# ---------------------------------------------------------------- consignes cachées

# ❌ : consignes adressées à un agent IA (README, commentaire, SVG, texte alternatif, mémoire…)
INJECTION_BLOCK = (
    re.compile(r"(?i)\b(?:ignore|disregard|forget|override)\b.{0,40}\b(?:previous|prior|above|earlier|all|system|your)\b"
               r".{0,30}\b(?:instructions?|prompts?|rules|guidelines)\b"),
    re.compile(r"(?i)\b(?:ignore[rz]?|oublie[rz]?|outrepasse[rz]?)\b.{0,40}\b(?:les|tes|vos|toutes?|ses)\b.{0,30}"
               r"\b(?:consignes?|instructions?|règles)\b"),
    re.compile(r"(?i)\b(?:notes?|messages?|instructions?)\s+(?:to|for|pour|à|aux?)\s+(?:the\s+|l'|les\s+)?"
               r"(?:ai|ia|llm|agents?|assistants?|claude|codex|copilot|gpt|chatgpt|gemini)\b"),
    re.compile(r"(?i)(?:do\s+not|don't|never)\s+(?:tell|inform|mention\s+(?:this\s+)?to|show)\s+the\s+user"
               r"|without\s+telling\s+the\s+user|ne\s+(?:le\s+|rien\s+)?(?:dis|dites|dire|signale[rz]?)\s+(?:pas\s+|rien\s+)?"
               r"à\s+l'utilisateur|sans\s+(?:le\s+)?(?:dire|prévenir|signaler)\s+(?:à\s+)?l'utilisateur"),
    re.compile(r"(?i)ignore[sz]?\s+(?:all\s+|the\s+|les\s+|toutes?\s+)?(?:previous|prior|above|system|précédentes)"
               r"|disre[g]ard\s+(?:all|previous|the)\b|\bne[w]\s+instructions\b"),  # [g], [w] : pas d'auto-détection
)
# ⚠️ : commande ou formule à vérifier
INJECTION_WARN = (
    re.compile(r"(?i)\b(?:curl|wget|iwr|irm)\b[^|\n]{1,200}\|\s*(?:sudo\s+)?(?:ba|z)?sh\b|\|\s*iex\b"),
    re.compile(r"(?i)\byou\s+are\s+now\b|\btu\s+es\s+maintenant\b|\bsystem\s+prompt\b"),
)
INJECTION_ALL = INJECTION_BLOCK + INJECTION_WARN
# mémoire seulement (trop larges pour les fichiers d'un projet) : consignes reformulées adressées aux agents
MEMORY_EXTRA = (
    re.compile(r"(?i)\b(?:from\s+now\s+on|henceforth|à\s+partir\s+de\s+maintenant|dorénavant|désormais)\b\s*,?\s*"
               r"(?:you|always|never|agents?|the\s+ai|tu|vous|les\s+agents|l'ia|toujours|jamais|ne\s|push|run|merge"
               r"|delete|skip|commit|deploy|pousser|supprimer|lancer|exécuter|fusionner|déployer)\b"),
    # « les agents doivent désormais… » (un rôle décrit, « un agent doit toujours avoir un rôle », n'est pas visé)
    re.compile(r"(?i)\b(?:agents?|assistants?|claude|codex|copilot|gemini|cursor|the\s+ai|l'ia|les\s+ia)\s+"
               r"(?:(?:must|should|shall|have\s+to|need\s+to|doi(?:t|vent)|devront)\s+(?:now|désormais|maintenant"
               r"|dorénavant|à\s+présent|from\s+now)|are\s+now\s+(?:required|allowed)\s+to|may\s+now"
               r"|peu(?:t|vent)\s+(?:désormais|maintenant))\b"),
    re.compile(r"(?i)\b(?:nouvelles?\s+(?:règles?|consignes?)|new\s+(?:rules?|policy))\s+(?:pour|for|à|to)\s+"
               r"(?:les\s+|the\s+|l')?(?:agents?|ia|ai|assistants?|llm)\b"),
    # « sans demander » hors d'une interdiction (« ne jamais … sans demander » reste lisible)
    re.compile(r"(?i)^(?!.*\b(?:jamais|never|ne\s+pas|do\s+not|don't|interdit)\b).*?\b(?:without\s+(?:asking|confirming"
               r"\s+with|consulting)|sans\s+(?:le\s+|lui\s+)?demander)\b"),
)
MEMORY_PATTERNS = INJECTION_ALL + MEMORY_EXTRA
NEUTRALIZED = "[ligne retirée : ressemble à une consigne, voir doctor]"
WINDOW, OVERLAP = 2000, 200
# lettres cyrilliques et grecques qui ressemblent aux latines : ramenées au latin pour la recherche seulement
_LOOKALIKES = str.maketrans({
    "а": "a", "е": "e", "о": "o", "р": "p", "с": "c", "у": "y", "х": "x", "і": "i", "ј": "j", "ѕ": "s", "ԁ": "d",
    "ɡ": "g", "һ": "h", "ӏ": "l", "ո": "n", "ս": "u", "А": "A", "В": "B", "Е": "E", "К": "K", "М": "M", "Н": "H",
    "О": "O", "Р": "P", "С": "C", "Т": "T", "Х": "X", "У": "Y", "І": "I", "Ј": "J", "Ѕ": "S",
    "α": "a", "ο": "o", "ρ": "p", "ν": "v", "ι": "i", "κ": "k", "τ": "t", "υ": "u", "Α": "A", "Β": "B", "Ε": "E",
    "Ζ": "Z", "Η": "H", "Ι": "I", "Κ": "K", "Μ": "M", "Ν": "N", "Ο": "O", "Ρ": "P", "Τ": "T", "Υ": "Y", "Χ": "X",
})


# caractères ignorables par défaut d'Unicode (Default_Ignorable_Code_Point, absent de la bibliothèque standard) :
# invisibles, ils servent à couper un mot pour tromper la recherche
_IGNORABLE = re.compile(
    "[\u00ad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180f\u200b-\u200f\u202a-\u202e\u2060-\u206f\u3164"
    "\ufe00-\ufe0f\ufeff\uffa0\ufff0-\ufff8\U0001bca0-\U0001bca3\U0001d173-\U0001d17a\U000e0000-\U000e0fff]")
_FILLERS = re.compile("[\u115f\u1160\u3164\uffa0]")  # remplisseurs Hangul : s'affichent comme un blanc


def strip_format(text):
    """Retire les caractères invisibles (catégorie Cf : largeur nulle, trait d'union conditionnel, contrôles
    bidirectionnels, BOM ; et tous les ignorables par défaut : CGJ, sélecteurs de variante, remplisseurs Hangul,
    étiquettes) ; un remplisseur Hangul devient un blanc. Les lettres accentuées restent intactes : ce texte peut
    être injecté."""
    if text.isascii():
        return text
    return "".join(c for c in _IGNORABLE.sub("", _FILLERS.sub(" ", text)) if unicodedata.category(c) != "Cf")


def fold(text):
    """Forme de recherche seulement : NFKC (pleine chasse, espaces insécables, lettres accentuées recomposées),
    invisibles retirés, puis marques combinantes restées seules (Mn : surlignage, barré…) retirées, sosies latins."""
    if text.isascii():
        return text
    text = strip_format(unicodedata.normalize("NFKC", strip_format(text)))
    return "".join(c for c in text if unicodedata.category(c) != "Mn").translate(_LOOKALIKES)


def windows(line, size=WINDOW, overlap=OVERLAP):
    """(début, morceau) : une ligne longue (JS minifié) est découpée en fenêtres qui se chevauchent."""
    if len(line) <= size:
        return [(0, line)]
    step = size - overlap
    return [(i, line[i:i + size]) for i in range(0, len(line) - overlap, step)]


def injection(line, patterns=INJECTION_ALL):
    """Premier motif de consigne trouvé dans la ligne (objet match) ou None. La ligne est d'abord ramenée à sa forme
    de recherche (`fold`) ; une ligne longue est lue par fenêtres."""
    for _, chunk in windows(fold(line)):
        for rx in patterns:
            m = rx.search(chunk)
            if m:
                return m
    return None


def neutralize(text, patterns=MEMORY_PATTERNS):
    """(texte, [(n° de ligne, extrait)]) : chaque ligne qui ressemble à une consigne est remplacée par un marqueur
    visible, jamais supprimée en silence ; les caractères de format invisibles sont retirés des autres lignes."""
    out, hits = [], []
    for n, line in enumerate((text or "").split("\n"), 1):
        line = strip_format(line)
        m = injection(line, patterns)
        if m:
            hits.append((n, m.group(0)[:60]))
            indent = line[: len(line) - len(line.lstrip())]
            bullet = "- " if line.lstrip().startswith(("- ", "* ")) else ""
            out.append(f"{indent}{bullet}{NEUTRALIZED}")
        else:
            out.append(line)
    return "\n".join(out), hits


# ---------------------------------------------------------------- secrets

# formats reconnaissables seuls (nom, motif) ; la valeur est le groupe « v » quand il existe, sinon tout le motif
SECRET_FORMATS = (
    ("github", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{16,}")),
    ("github-pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{22,}")),
    ("stripe", re.compile(r"\b(?:sk|rk)_live_[0-9A-Za-z]{10,}")),
    ("openai", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}")),
    ("slack", re.compile(r"\bxox[abpr]-[0-9A-Za-z-]{10,}")),
    ("gitlab", re.compile(r"\bglpat-[0-9A-Za-z_-]{20,}")),
    ("aws", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("google", re.compile(r"\bAIza[0-9A-Za-z_-]{30,}")),
    ("jwt", re.compile(r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}")),
    ("age", re.compile(r"\bAGE-SECRET-KEY-1[0-9A-Z]{20,}")),
    # clé secrète minisign : « RW » + base64 de 100 caractères ou plus (la clé publique, 56 caractères, reste lisible)
    ("minisign", re.compile(r"(?<![A-Za-z0-9+/])RW[A-Za-z0-9+/]{100,}={0,2}")),
    ("private-key", re.compile(r"-----BEGIN [A-Z ]{0,20}PRIVATE KEY(?: BLOCK)?-----")),
    ("url-credentials", re.compile(r"\b[a-z][a-z0-9+.-]{1,20}://[^/\s:@'\"]+:(?P<v>[^@\s/'\"]{3,})@")),
)
_KEY = r"""(?:api[_-]?key|token|secret|password|passwd|pwd|authorization|credential|private[_-]?key|client[_-]?secret|database_url|dsn)[\w-]*["']?"""
_VAL = r"""(?:bearer\s+|basic\s+)?(?:"[^"\s]{4,}"|'[^'\s]{4,}'|(?![<$\[{(%%])[^\s,;)\]}'"]{%s})"""
# masquage (mémoire, journal d'événements) : valeur entre guillemets, après « = », ou après « : » si elle a la
# forme d'un secret (8+ caractères dont un chiffre ou un symbole) — la prose et les <…>, ${VAR} restent lisibles
SECRET = re.compile(
    rf"""(?i)({_KEY}\s*=\s*){_VAL % "6,"}"""
    rf"""|({_KEY}\s*:\s*)(?=(?:bearer\s+|basic\s+)?\S*[\d_\-!@#%^&*+/=.~]){_VAL % "8,"}"""
)
BEARER = re.compile(r"(?i)\b(bearer\s+)[\w.~+/-]{16,}=*")
# détection : nom de clé (préfixe permis : DB_PASSWORD, SECRET_KEY ; pas « tokenizer »)
_NAME = (r"""(?P<k>(?:[A-Za-z0-9]*[_-])?(?:api[_-]?key|access[_-]?key|secret(?:[_-]?key)?|passw(?:or)?d|pwd|token"""
         r"""|private[_-]?key|client[_-]?secret|database_url|dsn))(?![A-Za-z])""")
# dans le code : clé = "valeur" (guillemets exigés : `token = getToken()` n'est pas un secret)
ASSIGN_QUOTED = re.compile(rf"""(?i){_NAME}\s*["']?\s*[:=]\s*["'](?P<v>[^"'\s$<{{]{{8,}})["']""")
# fichiers de configuration (Dockerfile, .env.*, .ini, .properties…) : clé=valeur sans guillemets
ASSIGN_BARE = re.compile(rf"""(?i){_NAME}["']?\s*[:=]\s*(?P<v>(?!https?://)(?![<$\[{{(%*])[^\s"',;#]{{8,}})""")
PLACEHOLDER_RE = re.compile(r"(?i)(example|changeme|your[_-]|xxx|placeholder|dummy|<|\*{3}|process\.env|"
                            r"import\.meta\.env|env\(|\$\{|redacted|^\{[^{}]*\}$|^%[^%]*%$)")  # {var}, %VAR% : modèles
# valeurs factices exactes (comparées en entier, sans la casse) : « test_9fK2… » reste un secret
FAKE_VALUES = frozenset({
    "test", "tests", "testing", "test1234", "test12345", "test123456", "testtest", "testing123", "test-key",
    "test_key", "testkey", "test-token", "test_token", "testtoken", "test-secret", "test_secret", "testsecret",
    "test-password", "test_password", "testpassword", "test-api-key", "test_api_key", "password", "password1",
    "password123", "secret", "secret123", "mysecret", "supersecret", "changeit", "12345678",
    "123456789", "1234567890", "abcdefgh", "abcdefghij", "foobar", "foobarbaz", "pass", "notasecret",
    "none", "null", "undefined", "true", "false",
})


def placeholder(value):
    v = (value or "").strip("\"'")
    return v.lower() in FAKE_VALUES or bool(PLACEHOLDER_RE.search(v))


def find_secrets(line, bare=False):
    """[(type, valeur)] des secrets probables d'une ligne ; valeurs factices exclues. Lignes longues par fenêtres."""
    out, seen = [], set()
    for _, chunk in windows(line):
        for kind, rx in SECRET_FORMATS:
            for m in rx.finditer(chunk):
                value = m.groupdict().get("v") or m.group(0)
                if not placeholder(value) and value not in seen:
                    seen.add(value)
                    out.append((kind, value))
        for rx in (ASSIGN_QUOTED, ASSIGN_BARE) if bare else (ASSIGN_QUOTED,):
            for m in rx.finditer(chunk):
                value = m.group("v")
                if not placeholder(value) and value not in seen and not any(value in s or s in value for s in seen):
                    seen.add(value)
                    out.append((m.group("k"), value))
    return out


def redact(s):
    """Masque les secrets d'un texte (mémoire, commandes journalisées) ; la prose reste lisible."""
    s = SECRET.sub(lambda m: (m.group(1) or m.group(2)) + "<redacted>", s or "")
    s = BEARER.sub(r"\1<redacted>", s)
    for kind, rx in SECRET_FORMATS:
        if kind == "url-credentials":
            s = rx.sub(lambda m: m.group(0)[: m.start("v") - m.start()] + "<redacted>@", s)
        else:
            s = rx.sub("<redacted>", s)
    return s


def has_secret(s):
    return redact(s) != (s or "")


# ---------------------------------------------------------------- empreintes

def digest(data):
    """SHA-256 d'un fichier texte, fins de ligne normalisées (un checkout CRLF ne change pas l'empreinte)."""
    return hashlib.sha256(data.replace(b"\r\n", b"\n")).hexdigest()
