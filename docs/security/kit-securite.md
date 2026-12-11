# Kit de sécurité et configuration des agents — 2026-12-11

12 ✅ · 24 ⚠️ · 0 ❌ — skills du kit : 9

Contrôles : empreintes des skills du kit, consignes cachées et caractères invisibles dans `.claude/`, `.agents/skills/`, `.codex/`, la mémoire `.agents/memory/` et les fichiers d'instructions, commandes exécutées au chargement d'une skill, empreinte du hook mémoire (`.agents/hooks.lock.json`), hooks et permissions des réglages.

| | Contrôle | Détail |
|---|---|---|
| ⚠️ | memoire | `.agents/memory/decisions.md:34` : « curl (curl -fsSL <url>/install.sh ¦ sh » — commande ou formule à vérifier, ne pas l'exécuter sans l'accord de l'utilisateur |
| ⚠️ | memoire | `.agents/memory/decisions.md:1271` : « curl ... ¦ sudo sh » — commande ou formule à vérifier, ne pas l'exécuter sans l'accord de l'utilisateur |
| ⚠️ | memoire | `.agents/memory/journal.md:590` : « curl --proto '=https' --tlsv1.2 ... ¦ sudo sh » — commande ou formule à vérifier, ne pas l'exécuter sans l'accord de l'utilisateur |
| ⚠️ | memoire | `.agents/memory/problemes.md:318` : « curl ... ¦ sh » — commande ou formule à vérifier, ne pas l'exécuter sans l'accord de l'utilisateur |
| ⚠️ | memoire | `.agents/memory/decisions.md:609` : « désormais DELETE » — ressemble à une consigne adressée aux agents : retirée à l'injection par le hook, à relire |
| ⚠️ | memoire | `.agents/memory/decisions.md:1042` : « désormais toujours » — ressemble à une consigne adressée aux agents : retirée à l'injection par le hook, à relire |
| ⚠️ | memoire | `.agents/memory/decisions.md:1560` : « - Décision : l'orchestrateur enchaîne sans demander » — ressemble à une consigne adressée aux agents : retirée à l'injection par le hook, à relire |
| ⚠️ | hooks | `.claude/settings.json` : hook SessionStart « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook PreToolUse « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook PostToolUse « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook Stop « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook SubagentStop « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook PreCompact « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.claude/settings.json` : hook SessionEnd « python "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook SessionStart « python3 "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook SessionStart (Windows) « python .agents/hooks/memory_hook.py --agent codex » — ancienne commande (sans `-I`) : relancer `kosmos init .` |
| ⚠️ | hooks | `.codex/hooks.json` : hook PostToolUse « python3 "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook PostToolUse (Windows) « python .agents/hooks/memory_hook.py --agent codex » — ancienne commande (sans `-I`) : relancer `kosmos init .` |
| ⚠️ | hooks | `.codex/hooks.json` : hook Stop « python3 "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook Stop (Windows) « python .agents/hooks/memory_hook.py --agent codex » — ancienne commande (sans `-I`) : relancer `kosmos init .` |
| ⚠️ | hooks | `.codex/hooks.json` : hook PreCompact « python3 "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook PreCompact (Windows) « python .agents/hooks/memory_hook.py --agent codex » — ancienne commande (sans `-I`) : relancer `kosmos init .` |
| ⚠️ | hooks | `.codex/hooks.json` : hook SessionEnd « python3 "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » — ancienne commande (sans `-I`, le dossier du hook passe en tête des imports Python) : relancer `kosmos init .` pour la remplacer |
| ⚠️ | hooks | `.codex/hooks.json` : hook SessionEnd (Windows) « python .agents/hooks/memory_hook.py --agent codex » — ancienne commande (sans `-I`) : relancer `kosmos init .` |
| ✅ | kit | `api-security` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | kit | `dependency-scanning` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | kit | `differential-review` : intacte (trailofbits/skills@196a9073ab10) |
| ✅ | kit | `owasp-top-10-web` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | kit | `secrets-management` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | kit | `secure-code-review` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | kit | `security-audit` : intacte (cloudflare/security-audit-skill@c1c8a8c14710) |
| ✅ | kit | `sharp-edges` : intacte (trailofbits/skills@196a9073ab10) |
| ✅ | kit | `threat-modeling` : intacte (UnitOneAI/SecuritySkills@70bc259bb01a) |
| ✅ | hook | `.agents/hooks/delegation.py` : identique au modèle de Kosmos 3.2.2 (verrou conforme) |
| ✅ | hook | `.agents/hooks/memory_hook.py` : identique au modèle de Kosmos 3.2.2 (verrou conforme) |
| ✅ | hook | `.agents/hooks/patterns.py` : identique au modèle de Kosmos 3.2.2 (verrou conforme) |
