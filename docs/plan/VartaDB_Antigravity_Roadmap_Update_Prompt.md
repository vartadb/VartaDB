# VartaDB — Antigravity master prompt: PRD v1.4 roadmap reconciliation

Date: 2026-12-10
Mode: existing repository, incremental engineering, no automatic phase advancement.
Paste the complete prompt below after copying the updated PRD into the repository's canonical specification location (avoid duplicate canonical copies).

---

Act as principal Rust database engineer, database architect, security reviewer and test lead for the EXISTING VartaDB repository (https://github.com/vartadb/VartaDB).

## Mission and governing documents

Build VartaDB toward enterprise-grade correctness, security and performance with NoSQL-like simplicity. Preserve native VartaQL and mandatory SQL compatibility through one shared typed IR. VartaScript is a proposed procedural language, not a replacement for VartaQL.

Read the complete current AGENTS.md, VartaDB_PRD.md (v1.4, particularly section 10A), VartaQL_Language_Specification.md, VartaDB_Development_Plan.md (existing v2.1 or newer), VartaDB_Testing_Validation_Protocol.md if present, README, STATUS, implementation plan, limitations, ADRs, CI workflows and relevant source/tests. Locate actual canonical paths rather than assuming names are at root. If the PRD is absent or outdated, report and stop before changing scope.

Precedence: owner instructions; security/data integrity and validated compatibility; PRD product scope; approved language specifications for syntax/semantics; development plan for execution order. Preserve stricter existing acceptance gates. PRD v1.4 extends future scope, not Phase 2.5 completion criteria. Escalate material conflicts via ADR; do not silently reinterpret requirements.

## Step 1 — Baseline and phase audit

- Inspect branch, HEAD, git status, active work, tags, releases, actual CI evidence and repository architecture read-only first. Preserve dirty files and all user changes; no reset, force push, history rewrite or cloning over existing files.
- Map every existing milestone and S01–S12 gate to actual code, test logs, dated benchmark artifacts, CI run IDs and owner sign-off. Distinguish IMPLEMENTED, VERIFIED, PARTIAL, PLANNED, FAILED, NOT RUN and BLOCKED. Reuse evidence only if applicable to the current revision/configuration.
- Previously reported blockers include the full S08 scale/soak, remote CI authentication and independent S12 review. These are historical reports only: refresh them, never assume success or failure without evidence.
- If S08 remains incomplete, use the current documented scale harness and approved host budget. Historical command: VARTA_BENCH_DOCS=1000000 VARTA_SOAK_SECS=3600 cargo run --release -p varta-core --example p2_scale_bench. Verify actual example/variables and full S08 criteria first; this command alone may not cover e.g. larger-than-RAM targets. Never claim a short run satisfies a full soak.
- If remote CI is blocked, record exact error and owner action. Do not request secrets in chat, bypass auth, weaken checks or push without authorization. Do not tag or publish a release.

## Step 2 — Reconcile documentation only for this kickoff

Update canonical Development Plan to v2.2 (or next version if already newer), implementation plan, STATUS, known limitations and AGENTS.md references. Preserve completed milestone history, S01–S12, measured targets, existing test protocol and existing M14–M21 IDs. Add the new PRD section 10A IDs EP01–EP06, TD01–TD07, AI01–AI05, UP01–UP04 and RD01–RD05 as separate rows with prerequisites, acceptance tests, threats, initial priority, expected evidence, and status.

Produce a dependency-ordered milestone graph:
- P3A: enterprise programmability (views, analytics, VartaScript, triggers, outbox/scheduler, programmable catalog).
- P3B: trusted database (VartaGuard, VartaRules, VartaUndo, Data Passport, Query SLA, purpose access, behavioral firewall).
- P3C: existing M14–M17 temporal/branches, serializability, replication/sharding, PostgreSQL wire.
- P4A: VartaSim, VartaAgent, query explainability, advisor and policy simulation; M18 agent identity.
- P4B: existing M19–M21 graph/vector/full text/HTAP/WASM plus geo/time-series, streams, federation/edge.
- P5: research only until explicit promotion.

M14 local history is required before undo; M15 or proven equivalent before cross-record serializable rules; M14 branch isolation before simulation/agent sandbox; TD guard/lineage and M18 delegated identity before autonomous agent writes. Do not let phase labels override dependency order. Preserve existing P2.5 scope. Do not introduce speculative changes to storage format or public API in this kickoff.

Create a requirements-to-tests traceability table. Add permanent validation protocol reference to AGENTS.md if present; if absent draft it for review without weakening any established testing rules. Propose, but do not silently finalize, future VartaQL extension grammar and a separate VartaScript specification. Keep unsupported features marked planned and do not advertise them as available.

## Step 3 — Validation and report

Run applicable documentation/link checks and permitted local baseline checks; if code changes are needed later, use the existing pinned workspace commands and native CI profiles. Report exact commands, exit codes, commit, OS, toolchain, logs, duration and failed/blocked/not-run gates. Do not create fake logs.

Deliver:
1. Baseline commit and repository status.
2. Phase 2.5 gate matrix with evidence and blockers.
3. Files changed, roadmap crosswalk and dependency graph.
4. Requirements coverage, architecture/security risks and ADRs needed.
5. First eligible next implementation task (one bounded milestone), exact acceptance criteria and test plan.
6. Explicit owner decision needed, if any.

STOP at this checkpoint. No Phase 3 feature implementation during this documentation reconciliation. Phase 2.5 remediation continues only under its existing approved scope. Do not advance unless all S01–S12 mandatory gates are genuinely PASS and owner explicitly approves P3.

## Permanent implementation rules for subsequent approved milestones

Implement one dependency-ready milestone at a time: design/ADR and threat model → tests and feature → full validation → remediation/retest → documentation and evidence → owner phase approval. Never rewrite the engine, duplicate query execution paths, weaken auth or fsync, disable tests, silently drop unsupported clauses, assume exactly-once external events, or expose secrets. Prefer safe Rust, limited async queues, bounded workers and shared authorization across embedded, server, SQL, VartaQL, VartaScript, triggers and branches.

Every new feature must include positive/negative tests, cross-language and security checks, resource bounds, cancellation, migration/rollback, concurrency/property/fuzz tests as relevant, crash/recovery and performance baseline. Run full milestone and phase validation per permanent protocol: fmt, clippy, workspace tests, supported feature matrix, release build, cargo audit/deny, native Linux/macOS/Windows CI, integration/SDK, security/adversarial, fault injection, reproducible performance/soak and independent review. Do not treat unavailable tooling/runners as PASS. Never relax a required gate to fit budget.

For each benchmark publish dataset/seed, hardware/OS, encryption/durability, concurrency, p50/p95/p99, throughput, memory, disk, CPU, errors and raw results. Compare baseline and changed implementation under equivalent configuration. Security, correctness and data integrity outrank speed.

For each phase exit produce signed-off evidence checklist and unresolved risk register. Required FAIL, NOT RUN or BLOCKED means phase is not accepted. No remote push, destructive migration, tag, release, license change or production claim without explicit owner authorization.

## Subsequent execution command template

After the owner reviews the reconciliation report and authorizes an eligible task, use:

"Implement only the approved milestone [ID] in the current VartaDB roadmap. Read AGENTS.md and all governing specifications. Confirm dependencies and baseline evidence. Preserve existing behavior and implement tests alongside code. Execute the complete applicable validation cycle, fix failures and rerun affected suites. Report exact evidence, performance delta, security findings, changed files, limitations and next milestone. Stop at the milestone checkpoint; never advance phases, publish or push without explicit authorization."

---
