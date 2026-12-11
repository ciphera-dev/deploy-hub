# Kit de sécurité et configuration des agents — 2026-12-11

24 ✅ · 7 ⚠️ · 0 ❌ — skills du kit : 9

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
| ✅ | hooks | `.claude/settings.json` : hook SessionStart « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook PreToolUse « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook PostToolUse « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook Stop « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook SubagentStop « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook PreCompact « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.claude/settings.json` : hook SessionEnd « python -I "$CLAUDE_PROJECT_DIR/.agents/hooks/memory_hook.py" --agent claude » |
| ✅ | hooks | `.codex/hooks.json` : hook SessionStart « python3 -I "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » |
| ✅ | hooks | `.codex/hooks.json` : hook PostToolUse « python3 -I "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » |
| ✅ | hooks | `.codex/hooks.json` : hook Stop « python3 -I "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » |
| ✅ | hooks | `.codex/hooks.json` : hook PreCompact « python3 -I "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » |
| ✅ | hooks | `.codex/hooks.json` : hook SessionEnd « python3 -I "$(git rev-parse --show-toplevel)/.agents/hooks/memory_hook.py" --agent codex » |
