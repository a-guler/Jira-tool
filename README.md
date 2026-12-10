# Jira Test Assistant

A small Rust service that works through a Jira project for your QA team:

1. **Learns the project**: reads epics, stories, bugs and existing tests, and writes a short project brief.
2. **Reports coverage**: which requirements have no tests, and how well the linked tests cover the rest (score 0–100).
3. **Finds missing tests**: untested acceptance criteria, negative paths, edge cases, regressions for bugs.
4. **Drafts new test cases**: title, preconditions, steps and expected results, type and priority.
5. **Adds them to Jira**: approved drafts become `Test` issues linked to their story (or all drafts, with auto mode).

All AI calls go through **your company's AI gateway** (OpenAI-compatible or Anthropic Messages format).
See [`docs/DESIGN.md`](docs/DESIGN.md) for the architecture.

## Quick start (demo, no credentials)

```bash
DEMO_MODE=true cargo run
# open http://127.0.0.1:8000 → Analyze project → Test case drafts → Approve → Add to Jira
```

Demo mode uses a fake "Demo Web Shop" Jira project and a rule-based fake AI.

## Connect to your Jira and AI gateway

```bash
cp .env.example .env     # fill in Jira and gateway settings
cargo run --release
```

| What | Settings |
|---|---|
| Jira Cloud | `JIRA_DEPLOYMENT=cloud`, `JIRA_EMAIL`, `JIRA_API_TOKEN` (create at id.atlassian.com → Security → API tokens) |
| Jira Data Center / Server | `JIRA_DEPLOYMENT=server`, `JIRA_API_TOKEN` = Personal Access Token |
| Where tests live | `JIRA_TEST_ISSUE_TYPE` (default `Test`), `JIRA_TEST_LINK_TYPE` (`Tests` for Xray, else `Relates`) |
| Acceptance criteria field | `JIRA_AC_FIELD=customfield_XXXXX` if your project keeps them in a custom field |
| OpenAI-compatible gateway | `AI_API_STYLE=openai`, `AI_BASE_URL=https://gateway/v1`, `AI_API_KEY`, `AI_MODEL` |
| Anthropic-format gateway | `AI_API_STYLE=anthropic`, `AI_AUTH_HEADER=x-api-key`, `AI_AUTH_PREFIX=`, `AI_MODEL=claude-opus-5-5` |
| Custom gateway auth | `AI_AUTH_HEADER` / `AI_AUTH_PREFIX` / `AI_EXTRA_HEADERS='{"x-cost-center":"qa"}'` |

Ask your gateway team for the base URL, the auth header name and the model names it exposes.

### Safety switches

- `AUTO_PUBLISH=false` (default): nothing is written to Jira until a reviewer approves the draft.
- `DRY_RUN=true`: publishing only logs what it would create.
- `MAX_PUBLISH_PER_RUN=25`: upper limit per publish.
- `REDACT_PII=true`: emails, tokens, IPs and card-like numbers are masked before text goes to the gateway.
- Every created issue gets the `ai-generated` label, so you can find or bulk-edit them later.

Use a Jira service account that can only browse the projects, create issues and link issues.

## REST API

| Method | Path | |
|---|---|---|
| GET | `/api/projects` | list projects |
| POST | `/api/projects/{key}/analyze` | run analysis, create drafts, return report |
| GET | `/api/projects/{key}/report?format=md` | latest report (JSON or Markdown) |
| GET | `/api/projects/{key}/drafts?status=draft` | list drafts |
| PUT | `/api/drafts/{id}` | edit a draft |
| POST | `/api/drafts/{id}/approve` · `/reject` | review |
| POST | `/api/projects/{key}/publish` | create approved drafts in Jira (`{"draft_ids":[1,2]}` optional) |

The API is a good hook for CI or a nightly job, e.g. `curl -X POST .../api/projects/ABC/analyze`.

## Development

```bash
cargo test          # pipeline, Jira parsing, and both gateway formats against local mock servers
cargo clippy --all-targets -- -D warnings
docker build -t jira-test-assistant . && docker run -p 8000:8000 --env-file .env -v jta:/data jira-test-assistant
```

```
src/
  config.rs     settings from env
  jira.rs       Jira REST client (JiraApi trait)
  ai.rs         AI gateway client (Ai trait), redaction, JSON repair
  analyzer.rs   analysis pipeline + Markdown report
  publisher.rs  approved drafts → Jira issues + links
  store.rs      SQLite: reports and drafts
  server.rs     axum routes; serves static/index.html
  demo.rs       fake Jira + fake AI
```
