---
name: weiter
description: >-
  Session-Start und Fortsetzungs-Check für clustertop. Nutzen, wenn der User
  "/weiter", "weiter", "was steht an?" oder eine Session neu startet: prüft
  HANDOFF.md, git status, docs/roadmap.md sowie offene issues/ und issues/plans/,
  fasst Stand und nächsten Schritt zusammen und wartet auf Freigabe vor der Ausführung.
---

# Weiter / Session-Fortsetzung

Führe diesen Ablauf **read-only** aus, bevor du Code änderst oder Subagenten startest:

1. **Stand einsammeln:**
   - Prüfe, ob `HANDOFF.md` existiert, und lies sie falls vorhanden.
   - Prüfe `git status -s` und `git log -n 3 --oneline`.
   - Sichte `docs/roadmap.md`, die offenen Dateien unter `issues/*.md` (ohne `issues/closed/`) und die zugehörigen Pläne in `issues/plans/`.
2. **Kompakt berichten:**
   - **Stand:** Letzter Commit/Tag, ggf. uncommitted Changes, abgeschlossene Meilensteine.
   - **Nächster Schritt:** Konkretes nächstes Arbeitspaket laut `HANDOFF.md` / `docs/roadmap.md` / offenem Issue + Plan (inkl. Dateilinks).
   - **Geplantes Setup:** Kurzer Vorschlag, wie es als dünner Subagent-Manager umgesetzt wird (`research` mit `flash` falls nötig, `ct-coder` mit `inherit` + `./scripts/check.sh`, `ct-verifier` mit `pro` für den Diff-Check).
3. **Auf Freigabe warten:**
   - Starte **keine** Schreibaktionen oder Coding-Subagenten ohne explizites OK des Users.
