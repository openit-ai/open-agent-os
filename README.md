# Open Agent OS

### Your agent. Your machine. Your rules.

**The self-hosted agent OS that starts with a single URL — and grows with you from one mini PC to a company of 50 people.** Built on [Hermes Agent](https://hermes-agent.nousresearch.com/docs). Open source (Apache 2.0) for Personal & Project · source-available (BSL 1.1) for Company.

[한국어](README.ko.md) | **English**

<p align="center">
  <img src="assets/oaos-logo.jpg" alt="OAOS logo" width="220" />
</p>

> **The promise:** install Hermes Agent, open its chat, and hand it this repository's URL — *"set up openit-ai/open-agent-os."* The agent explains the three editions, installs the one you choose, asks for a few one-tap gates (open a link, make a choice, paste a value), then tests everything end-to-end and reports. Setup is a conversation, not a manual.

---

## Why Open Agent OS?

**Yours, not rented.** Your agent lives on your hardware — a mini PC at home, a VPS for your team, your company's server. Conversations, files, and knowledge stay there. No per-seat cloud pricing, no data leaving your premises, no service you cannot walk away from.

**One URL is the whole setup.** The bootstrap is a conversation. The agent reads this repository, explains your options, runs the installation, verifies every step with real checks, and hands you a working system. You never paste a command you do not understand.

**Enterprise capability at indie cost.** The Personal edition runs on an N100-class mini PC with a low-cost flat LLM plan (≈ $10/month). The tools you already use — Telegram, Mattermost, Outline, Slack, Notion, Google Workspace, Microsoft 365 — get connected, not replaced. No new subscriptions.

**A second brain that compounds.** Every conversation, document, and decision can be filed into your own wiki, and the agent maintains the cross-references and consistency. Unlike a stateless chatbot, your context accumulates into an asset — and the asset stays yours.

**Start small, never re-platform.** Personal → Project → Company on one core. Begin with yourself; add teammates, shared knowledge, and governance when you are ready. Same skills, same files, same agent — just more of them.

**Safe by design, governed at scale.** Destructive actions need your approval. Secrets live in one protected place and are never echoed. At company scale you get policy, audit, and admin controls — from a platform that already runs in production.

## The one-URL experience

```text
You    set up openit-ai/open-agent-os

Agent  Sure — three editions: Personal (one person), Project (small team),
       Company (5–50 people). This machine fits Personal. Proceed?

You    yes

Agent  Installing… ✓ host prep  ✓ Hermes
       G1: pick an LLM plan, then type its key at the hidden prompt
       (bash bootstrap/bin/oaos-secret-set OPENCODE_GO_API_KEY)  ✓ test reply OK
       G2/G3: bot token and your numeric user ID, same hidden prompt
       ✓ getMe OK  ✓ allowlist numeric  ✓ gateway running  ✓ wiki seeded
       ✓ harness drafted  ✓ daily backup + gateway watchdog scheduled
       Verify: 15 PASS · 0 FAIL · MANUAL pending: reboot survival, chat
       round-trip, allowlist, harness seeding conversation

Agent  Installed; four checks need you. Message the bot, reboot once when
       convenient, and let's finish SOUL/USER together. Then try:
       "brief me every morning at 8." Full recipe list: docs/cookbook.md
```

## Editions

**Personal targets Ubuntu (Linux), Apple Silicon macOS, and Windows 11 with Git Bash.** Installer and verifier scripts now have all three lanes. Linux smoke and macOS/Windows mocks passed locally, and the three-runner CI matrix (ubuntu/macos/windows) passes (2026-09-27); real-device installation/login checks are still pending. Project and Company remain Ubuntu LTS server paths.

| | **Personal** | **Project** | **Company** |
|---|---|---|---|
| For | one person | a small team (2–6) | a company (5–50) |
| Runs on | a mini PC (N100-class, 16 GB) | one VPS (4 vCPU / 16 GB / 200 GB) | Project + governance layer |
| Install | Linux: host packages + systemd; macOS: official Hermes `install.sh` + launchd; Windows 11 Git Bash: official `install.ps1` + ONLOGON task/Startup fallback | signed apt packages and pinned Outline source under systemd | inherits Project host services |
| Chat | Telegram | Mattermost + Telegram | + Slack *(optional)* |
| Knowledge | git wiki + Obsidian | Outline + git wiki | + Notion *(optional)*, permission-aware index |
| Mail | personal (Himalaya) | dedicated bot mailbox | existing suite integration |
| Models | one low-cost flat plan | low-cost flat plan | multi-LLM routing (premium optional) |
| Governance | minimal | team accounts | policy, approvals, audit, vault, admin console |
| New cost | ≈ $10/month LLM plan | + server | + governance infrastructure |

> **Cost note.** Google Workspace, Microsoft 365, Slack, and Notion are services a company already uses and pays for. OAOS **connects to them** — they are not an added cost of this solution. The only new costs are the solution itself (server and LLM flat plan).

## What you can do with it

- **Personal** — morning briefings, inbox triage, filing knowledge into your wiki, scheduled reminders, research summaries. All from your phone, in Telegram.
- **Project** — a team assistant in Mattermost, meeting notes that become wiki pages, weekly reports, shared document search, a dedicated bot mailbox.
- **Company** — a governed personal agent for every member, permission-aware company knowledge search, policy and audit across the fleet, optional Slack / Notion / Workspace / 365 integration.

## Computer use — the agent's hands

The agent doesn't just answer — it can operate the browser and applications on the machine where it runs. It drafts documents, enters data into work portals, and gets official paperwork issued for you — while risky actions like payments, sending, and deletions always pass through your approval first.

- **Hangul (HWP) documents** — drafts form-based HWPX documents (grant applications, proposals, bids, official letters); you do the final polish in Hancom Docs (web) or your own Hancom Office.
- **Work portals** — automates login and repeated entry on accounting, tax, and ERP sites. Korean public certificates (공동인증서) stay in your local vault; signing and submission run only after approval.
- **Government paperwork** — from application through payment, issuance, saving, and a wiki record. Payment steps pause for your approval.

Setup (the browser-automation environment) is guided by the agent. Step-by-step recipes: [Cookbook §6](docs/cookbook.md). Credential typing stays vault-only by default; the local owner may opt in on a Personal machine — [design](docs/computer-use-credential-typing.md). On the Company edition, computer use is governed by the same policy, approvals, and audit.

## Quick start — "One URL"

```text
1. Install Hermes Agent        → official installer: https://hermes-agent.nousresearch.com/docs
2. Tell it this repository     → e.g. "set up openit-ai/open-agent-os"
3. Follow the agent            → README → START-HERE → installs skills/oaos-bootstrap
4. Pick an edition             → Personal / Project / Company
5. Gates (3–6)                 → click links, choose options, type keys/tokens at a hidden prompt (each checked right away: model test reply, Telegram getMe, numeric user ID)
6. Verify & report             → services, responses, files, wiki, cron; real reboot/login needs a device check
```

The agent does the reading, the file edits, and the commands. You only handle the gates. See [`START-HERE.md`](START-HERE.md) (agent-facing) and [`skills/oaos-bootstrap/SKILL.md`](skills/oaos-bootstrap/SKILL.md).

## Repository map

```text
skills/        Hermes skills shipped with OAOS — oaos-bootstrap, oaos-ops, outline-wiki (Project) (+ optional: promo-video-generation, higgsfield-media-generation, figma-design-generation, naver-cafe-manager, naver-blog-manager, sketchup-design-generation, vps-youtube-content)
harness/       config file templates (SOUL/USER/MEMORY/AGENTS) + seeding guide
editions/      Edition landing pages — personal / project / company
docs/          architecture.md · cookbook.md · faq.md · adr/ (design decisions) · spec/ (component specifications)
bootstrap/     install & verify automation — shared lib + per-edition verify
crates/        Rust tools — oaos (CLI), oaos-env (Hermes .env rules), oaos-portal (Project portal)
```

## Skills

Core skills ship with OAOS — plain `SKILL.md` packages installable with Hermes:

- **[`skills/oaos-bootstrap`](skills/oaos-bootstrap/SKILL.md)** — the bootstrap orchestrator: environment check → edition selection → setup → gates → verify → report. This is what runs when you hand your agent this repository's URL.
- **[`skills/oaos-ops`](skills/oaos-ops/SKILL.md)** — day-2 operations: health checks, backups, updates, restores, log inspection.
- **[`skills/outline-wiki`](skills/outline-wiki/SKILL.md)** — Project: search, read, create and update Outline documents as the non-admin AI-agent account (gate G8). The Project installer installs it after G8; the token stays in the Hermes `.env`.

```bash
hermes skills install openit-ai/open-agent-os/skills/oaos-bootstrap
hermes skills install https://raw.githubusercontent.com/openit-ai/open-agent-os/main/skills/oaos-bootstrap/SKILL.md
```

Optional extension skills — bring your own API keys:

- **[`skills/promo-video-generation`](skills/promo-video-generation/SKILL.md)** — 20-second live-action promo videos for a place: chat interview → live-action images → shot script → generation (Higgsfield Seedance 2.5 / Kling 3.0). Quote-and-approve before every run.
- **[`skills/higgsfield-media-generation`](skills/higgsfield-media-generation/SKILL.md)** — the generation helper: images and videos via the Higgsfield API (submit → poll → download), with cost estimates built in.
- **[`skills/figma-design-generation`](skills/figma-design-generation/SKILL.md)** — design inside Figma from chat through the official Figma MCP server: screens, components, diagrams, and design-to-code handoffs — screenshot-reviewed before delivery. Works with a free Figma account; one browser login connects it.
- **[`skills/naver-cafe-manager`](skills/naver-cafe-manager/SKILL.md)** — run a Naver cafe from chat: keyword monitoring with new-post alerts, draft-first post writing, comment review & replies, and article text + photo collection — cookie-authenticated Playwright, verified live (writes stay draft-first by design).
- **[`skills/kakaotalk-agent`](skills/kakaotalk-agent/SKILL.md)** — proposal (ADR 0004): the agent's own KakaoTalk account on an Android phone — records chats per speaker, minutes, search and approved replies through the official app's notifications (`oaos-kakao` relay · bridge · MCP). Needs a dedicated number and phone; check the ADR's policy and privacy notes first.
- **[`skills/naver-blog-manager`](skills/naver-blog-manager/SKILL.md)** — run Naver blogs from chat: new-post watching, draft-first writing, comment review & replies, and a collection pipeline that saves articles as markdown with original-resolution images (zip output supported) — verified live.
- **[`skills/sketchup-design-generation`](skills/sketchup-design-generation/SKILL.md)** — 3D models from chat with SketchUp: exact-dimension builds (dimensions are typed, not dragged) and SKP/PNG/STL exports through a headless SketchUp for Web session — or bridge desktop SketchUp via the open SketchUp-MCP server.
- **[`skills/vps-youtube-content`](skills/vps-youtube-content/SKILL.md)** — fetch YouTube transcripts on a VPS when YouTube's IP / bot wall blocks the default path: diagnose the block, then work a cheapest-first recovery ladder — yt-dlp player-client rotation → PO Token provider → credential-free reader proxy → user-approved routes only.

```bash
hermes skills install openit-ai/open-agent-os/skills/promo-video-generation
hermes skills install openit-ai/open-agent-os/skills/higgsfield-media-generation
hermes skills install openit-ai/open-agent-os/skills/figma-design-generation
hermes skills install openit-ai/open-agent-os/skills/naver-cafe-manager
hermes skills install openit-ai/open-agent-os/skills/naver-blog-manager
hermes skills install openit-ai/open-agent-os/skills/sketchup-design-generation
hermes skills install openit-ai/open-agent-os/skills/vps-youtube-content
```

Skills are how OAOS grows: add MCP servers and skills, and the agent gains capabilities without changing the core.

## Harness & configuration files

The agent's identity and memory are plain markdown files on your machine — plus a wider configuration surface around them:

- **`SOUL.md`** — the persona and working principles *you* define (you own this file).
- **`USER.md`** — your profile; the agent maintains it automatically from your conversations (you can edit it anytime).
- **`MEMORY.md`** — the agent's own notes; written and maintained by the agent, correctable by you.
- **`AGENTS.md`** — per-project instructions (for team/company workspaces).

Settings (`config.yaml`), secrets (`.env`), skills, and schedules complete the surface — all mapped in [`harness/README.md`](harness/README.md), with templates and a seeding guide so your agent starts with a sane, personal harness instead of a blank one.

## Cookbook & FAQ

- **[`docs/cookbook.md`](docs/cookbook.md)** — what to actually do, day one and beyond: briefings, knowledge filing, mail, schedules, team reports, governance flows, computer use, backups.
- **[`docs/faq.md`](docs/faq.md)** — setup, gates, operations, security, costs, editions.

## Company edition base

The Company edition is in this repository under [`editions/company/`](editions/company/) (BSL 1.1): installer phases C01–C17, checksummed PostgreSQL migrations and real-database read-backs for member mapping, personal assistants, an owner-bound secret vault, policy + just-in-time approvals, an append-only audit ledger, permission-aware search, LLM routing and an admin console. Policy, approvals, vault and routing are enforced at the database level (functions, triggers, row-level security); wiring them into a runtime assistant service API, console approval forms, OAuth callbacks and Slack events is still pending, and optional integrations are not `verified` without a real external round-trip.

- Scope, setup flow, and licensing: [`editions/company/README.md`](editions/company/README.md)

## Architecture at a glance (v2.3)

```mermaid
flowchart TB
    E3["Company — 5–50 people / multi-LLM, governance, optional integrations"] --> E2["Project — small team / Mattermost, Outline, bot mailbox"]
    E2 --> E1["Personal — one person / Telegram, second brain"]
    E1 --> CORE["Common core — skills, knowledge, policy concepts, secret rules"]
    CORE --> RT["Runtime layer — Hermes Agent, adapters for surfaces"]
```

Full detail: [`docs/architecture.md`](docs/architecture.md).

## Roadmap

| Phase | Scope | Done when |
|---|---|---|
| **P0 — Bootstrap MVP (Personal)** | README/START-HERE, `skills/oaos-bootstrap`, `editions/personal` install, `bootstrap/verify` | Clean machine: one URL → ≤5 gates → all verify checks pass |
| **P1 — Project** | Project install/verify and Personal→Project migration scripts are available | End-to-end run on a fresh VPS + migration proof pending |
| **P2 — Company** | absorb existing platform, optional integrations (Slack/Notion), multi-LLM routing, governance | Full test suite green + runtime read-back + regression pass |

**Status (2026-11-16):** Company phases C01–C17 (installer stages, verifiers, migrations 001–012) are merged on `main`, and every Company smoke suite runs in CI against temporary PostgreSQL clusters. P2 is not yet declared done: the full C01–C17 run with runtime read-back on a real Ubuntu LTS server is still pending.

## Release binaries

From v2.3.0 each [release](https://github.com/openit-ai/open-agent-os/releases) carries prebuilt Rust tools: `oaos` for Linux x86_64/aarch64 (static), Apple Silicon macOS and Windows x64, and `oaos-portal` for Linux, with `SHA256SUMS` and build provenance.

- Check a download: `sha256sum -c SHA256SUMS` or `gh attestation verify <file> --repo openit-ai/open-agent-os`.
- The installer helper (`bootstrap/lib/oaos-bin.sh`) uses a binary only when it matches the checksum committed in [`bootstrap/oaos-bin.lock`](bootstrap/oaos-bin.lock); a mismatch stops the install, and without a binary the Shell implementation is used. You never need a Rust toolchain.
- Why Rust and in what order: [ADR 0003](docs/adr/0003-rust-language-transition.md).

## License

Licensing is per edition:

- **Personal & Project editions** — [`LICENSE`](./LICENSE) (Apache License 2.0). Open source: free to use, modify, and distribute, including commercial use.
- **Company edition** — [`LICENSE-COMPANY`](./LICENSE-COMPANY) (Business Source License 1.1). Source-available: evaluation, development, and testing use is granted; production or commercial use requires a commercial license. Converts to Apache License 2.0 on the Change Date (2030-08-27).

Copyright (c) 2026 OpenIT Co., Ltd.

## Documentation index

- [`docs/architecture.md`](docs/architecture.md) — v2.3 three-edition design (canonical) · [`docs/adr/`](docs/adr/README.md) decisions · [`docs/spec/`](docs/spec/) specifications
- [`START-HERE.md`](START-HERE.md) — the agent-facing bootstrap procedure
- [`docs/cookbook.md`](docs/cookbook.md) · [`docs/faq.md`](docs/faq.md)
- [`harness/README.md`](harness/README.md) — agent configuration files
- [`skills/oaos-bootstrap/SKILL.md`](skills/oaos-bootstrap/SKILL.md) · [`skills/oaos-ops/SKILL.md`](skills/oaos-ops/SKILL.md) · [`skills/promo-video-generation/SKILL.md`](skills/promo-video-generation/SKILL.md) · [`skills/higgsfield-media-generation/SKILL.md`](skills/higgsfield-media-generation/SKILL.md) · [`skills/naver-cafe-manager/SKILL.md`](skills/naver-cafe-manager/SKILL.md) · [`skills/naver-blog-manager/SKILL.md`](skills/naver-blog-manager/SKILL.md) · [`skills/vps-youtube-content/SKILL.md`](skills/vps-youtube-content/SKILL.md)
- [`editions/personal`](editions/personal/README.md) · [`editions/project`](editions/project/README.md) · [`editions/company`](editions/company/README.md)
