---
name: issue-triage
description: Triage Rubylight or Nightjar issues, reproduce symptoms and follow up with reporters.
---

# Triage

1. Read the body and comments. Search open and closed duplicates. Target `RamazanKara/Rubylight` or `RamazanKara/nightjar` explicitly (`gh -R <repo>`).
2. Compare the exact version from form, log or diagnostics with published releases. Avoid repeating `issue-version-check.yml` comments. For older builds check `git log <tag>..origin/main -- <area>` and `git tag --contains <sha>` before claiming a fix shipped.
3. Isolate each attachment in a fresh directory outside Git. Never execute it. Use `python -I` to read data. Never repost private logs or dumps.
   - Host `butterpollo-support.zip` contains diagnostics, logs and available crash data. Otherwise request `C:\ProgramData\Butterpollo\config\logs\butterpollo.log` and adjacent `service.log`.
   - Nightjar exports `nightjar-problem.txt` via Settings → App → Report a problem. Search the relevant troubleshooting guide and reproduce with the narrowest test. Isolate hardware runs.

## Decide and reply

- Prioritize meaningful bugs and broad user needs. Fix the root cause with a regression test, focused checks and fragment in `rust/release/notes.d/` or `client/notes.d/`. Explain any better measured default or simpler fix.
- Leave major design, protocol or breaking changes and borderline decisions open with a proposal. For missing evidence request only what's needed and label `needs info`.
- Move new facts to the original, link it, label `duplicate` and close duplicates. Explain and close niche, high-maintenance, unsupported or placebo requests as `not planned`. Never work around third-party host bugs in Nightjar.
- Keep reporters updated. Once landed, reply without asking, name the fix and shipped version or next build, request a retest and close. Keep local testing limitations in maintainer reports. Never claim unrun tests passed. No mod names or port credits.
- For outside contributions follow [merge-pr](../merge-pr/SKILL.md).
