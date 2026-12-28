# Jira Test Assistant — Design

## 1. Goal

A tool that, for any Jira project:

1. **Learns the project** – reads epics, stories, bugs, components and existing test cases, and builds a short "project brief".
2. **Analyzes coverage** – maps every requirement (story/bug) to the test cases linked to it.
3. **Reports gaps** – stories with no tests, and stories whose tests miss scenarios (negative paths, edge cases, acceptance criteria not exercised).
4. **Suggests new test cases** – structured tests (title, preconditions, steps, expected results, priority, type).
5. **Prepares drafts** – suggestions are saved as drafts that the user can edit, approve or reject.
6. **Adds them to Jira** – approved drafts (or all drafts, if auto mode is on) are created as Jira issues and linked to the story they cover.

All AI calls go through the **company AI gateway**. Jira and AI credentials never reach the browser.

## 2. Architecture

```
 ┌────────────────────┐        ┌─────────────────────────────────────────────┐
 │  Web UI (browser)  │  HTTP  │  Backend (Rust · axum · tokio)              │
 │  - project picker  │◄──────►│                                             │
 │  - coverage report │        │  ┌───────────┐   ┌──────────────────────┐   │
 │  - draft review    │        │  │ Analyzer  │──►│ AI Gateway client    │───┼──► Company AI gateway
 │  - push to Jira    │        │  │ pipeline  │   │ (openai | anthropic) │   │    (OpenAI-compatible
 └────────────────────┘        │  └─────┬─────┘   └──────────────────────┘   │     or Anthropic format)
                               │        │                                    │
                               │  ┌─────▼─────┐   ┌──────────────────────┐   │
                               │  │ Jira      │   │ Draft store (SQLite) │   │
                               │  │ client    │   │ drafts, runs, audit  │   │
                               │  └─────┬─────┘   └──────────────────────┘   │
                               └────────┼────────────────────────────────────┘
                                        ▼
                                  Jira Cloud / Data Center (REST API v2)
```

| Module | File | Responsibility |
|---|---|---|
| Config | `src/config.rs` | Reads env / `.env`: Jira URL and auth, gateway URL, auth and model, behaviour flags |
| Settings | `src/settings.rs` | Settings edited in the web UI: validated partial updates stored in SQLite on top of `.env`; secrets never returned; clients rebuilt live on save |
| Jira client | `src/jira.rs` | `JiraApi` trait + REST client: JQL search (paginated, Cloud and Server/DC; on Server/DC the pages after the first are read in parallel, `later_pages`, in Jira's own page size, `SERVER_PAGE` asked), parse issues and links, create issues, create links |
| AI gateway client | `src/ai.rs`, `src/gateway.rs`, `src/answer.rs`, `src/loose_json.rs` | `Ai` trait; `Gateway` with OpenAI-compatible, Responses and Anthropic Messages adapters that learns what each model accepts; a reader that takes an answer in any form; `Entries` for questions about many issues (§ Any model); retries, timeouts |
| Privacy | `src/privacy.rs`, `src/pictures.rs` | `Private` and `PrivateEmbedder` wrap the AI and the embedding model: everything sent is masked in one place, names come back in the answer, each request is listed; whether the model reads images |
| Embeddings | `src/embed.rs` | Optional OpenAI-compatible embedding client; learns how many texts and how long a text the server takes; vectors cached in SQLite; cosine similarity for unlinked-test matching and duplicate detection |
| Analyzer | `src/analyzer.rs` | Pipeline: fetch → brief → coverage map → gap analysis (batched) → report + drafts; Markdown export |
| Draft store | `src/store.rs` | SQLite (bundled): reports, drafts, review status, created Jira keys |
| Publisher | `src/publisher.rs`, `src/publish_fields.rs` | Turns approved drafts into Jira issues and links, assigned and in their test set; dry-run and per-run cap; suggestions for the fields |
| API + UI | `src/server.rs`, `static/index.html` | REST endpoints (axum); the one-page review UI is compiled into the binary |
| Demo mode | `src/demo.rs` | Fake Jira and fake AI so the app runs with no credentials |
| Secrets | `src/secrets.rs` | `SecretStore` trait: tokens in the database (server) or the OS credential manager (desktop, via `keyring`) |
| Model catalog | `src/catalog.rs` | Lists the models of the AI / embedding server (`GET /v1/models`, Anthropic and Ollama shapes too) for the settings page |
| Light model | `src/ai.rs` (`Tier`, `Light`) | Requests carry a tier: `Main` or `Light`. The gateway sends `Light` to `AI_LIGHT_MODEL` (main model if unset). The brief is always `Light`; stories under `AI_LIGHT_STORY_TOKENS` too, batched separately |
| Kinds of AI work | `src/ai_work.rs` | `Work::of` (by the type of the answer): analysis, drafts, checks. Set for the time of a question (`ask`); the gateway takes the model (`Settings::model_for`) and the thinking level of that kind |
| What a server supports | `src/learnt.rs` | `Learnt`: the form of request that works per model, found out by one request at a time and shared by all clients of a server; `Memory` keeps it in the database for 14 days (`ai_learnt`), only after an answer proved it. The thinking level is given up last: another level (`not_levels`), LiteLLM's `allowed_openai_params` (`pass_level`), and a level that has worked (`levels`) only after four refusals in a row |
| Usage | `src/usage.rs` | `UsageLog`: requests, tokens, time and failures per day, project, feature and model (table `ai_usage`, 400 days) |
| Comparison of two models | `src/ai_compare.rs` | Both models get the question of the analysis for the same stories, one model after the other; the last result per project is kept (`ai_compare:<project>`) |
| Instructions in texts | `src/addressed.rs` | `RULE`, part of every question: texts of others are material. Finds texts that speak to an AI and whose they are; `plain` keeps a text from starting a new entry (`===`) |
| AI server trouble | `src/ai_trouble.rs` | Tells a used-up quota from a busy server and a content filter from a missing permission; words for refusals and lost connections |
| Limits | `src/limits.rs` | `Metered` wraps every AI backend: waits for requests/tokens-per-minute limits and counts tokens (server `usage`, else estimated) and the time spent waiting for answers (`Totals::ai_ms`); token estimates for batch sizing. Also lets the backup model answer (`ask_backup`) while a model is unavailable, out of quota or busy for more than a minute |
| Progress | `src/progress.rs` | Progress of a running analysis: stage, stories done, re-used and failed, time left; cancel flag; each step's time, AI answers and AI wait (`StepTime`), saved with the report as `totals.timings` |
| Updates | `src/updates.rs` | `Updater` trait and shared update status (checking, available, downloading, installing, restarting) |
| Desktop app | `src-tauri/` | Tauri v2 shell: starts the server on a random `127.0.0.1` port, opens it in a native window, implements `Updater` with the Tauri updater |

The same code ships two ways:

- **Web server**: a single static binary (plus a SQLite file), easy to run on a VM, in Docker or in Kubernetes.
- **Desktop app** (Windows, macOS, Linux): the server runs inside the app on a random loopback port and the UI opens in a native window.
  The database lives in the user's app-data folder.

### In-app updates

```
 GitHub release vX.Y.Z ── latest.json (version, notes, per-platform URL + signature)
          ▲                         │
 tag push │ Release workflow        ▼  check at startup / "Check now"
 (tauri-action: build, sign)    Desktop app ── download ── verify minisign signature ── install ── restart
```

- `CHANGELOG.md` (English and Turkish per version) is compiled into the app and its last 15 versions are the notes of
  every release. `changes.rs` reads both: `GET /api/update/changes` gives the changes of the installed version and of
  the one that waits; `changes_seen` remembers the version whose changes were offered after an update.
- The Release workflow (`.github/workflows/release.yml`) runs on a push to `dev` with a new version, or on a `v*` tag.
  At the same time it runs all tests and builds the Windows installers, signs the update files with
  `TAURI_SIGNING_PRIVATE_KEY` and uploads them with `latest.json` to a draft release. The job `publish` publishes the draft only when
  every test has passed.
- The app has the matching public key compiled in, so it rejects any file that is not signed with the project key,
  even when it comes from the right URL. Release builds accept only https update servers.
- The UI polls `GET /api/update`; `POST /api/update/install` starts the download and shows its progress.
  `UPDATE_ENDPOINT` can point the app at an internal mirror.
- Versions come from one place: `[workspace.package] version` in `Cargo.toml`.

### Long-lived projects

- `project_prefs` setting: the pinned projects and the last one used. They are stored on the
  server, because the desktop app's port and so its browser storage change on every start.
- `report_history`: one small JSON summary per analysis, kept for good:
  - totals;
  - category counts;
  - change counts.
  Full reports are pruned to the latest 20 per project, in the same transaction as the insert.
- `totals.tokens` counts the whole run: the report is saved before the questions for the team and
  the lessons from rejected drafts, so `set_report_tokens` writes the final count into the latest
  report and its history entry afterwards (the progress card and the report show the same total).
- `GET /api/projects/{key}/report?optional=1` answers `null` for a project without a report (the
  page asks before the first analysis; a 404 shows as an error in the browser console).
- Each report has a `changes` block from `changes_since(previous, rows)`:
  - new and removed keys;
  - *worse* or *better*: a move to a more or less urgent group, or a score change of 10 or more
    within the group. Stories that were not analysed are skipped.
- The scheduler checks every 5 minutes. It starts a background analysis for each pinned project
  whose last summary is older than `auto_analyze_hours`, one at a time. It skips the pass until
  Jira and the AI are configured.
- With an optional local time window (`auto_analyze_from`/`to`, may cross midnight; `schedule.rs`),
  nothing starts outside the window.
  - A project is due when its interval has passed. It is also due when it has not run since the
    window opened and `interval - window length` has passed, so nightly runs do not drift.
  - When the window closes, the running automatic job is cancelled with a note. Its finished
    stories are cached, and no report is saved, so the project is still due in the next window
    and continues there.

## 3. Pipeline in detail

1. **Fetch** (Jira, no AI)
   - Requirements: `project = KEY AND issuetype in (Story, Bug) AND statusCategory != Done` (JQL configurable).
     The extra filter says which stories are analyzed, not which exist: whatever looks for something that is
     *missing* (test links in field review, missing stories, specifications, NCR verification) uses
     `fetch_all`, which also reads the stories the filter leaves out (`Fetched.others`, the newest 5000).
   - Tests: `project = KEY AND issuetype = Test` (issue type configurable; Xray/Zephyr use `Test` too).
   - For each issue: summary, description, acceptance-criteria custom field (optional), components, labels, parent/epic, issue links.
2. **Project brief** (1 AI call) – the model gets a compact listing of epics/stories and returns: domain summary, main modules, user roles, key risks. Cached per project and reused in every later prompt so the model "knows" the project.
3. **Coverage map** (no AI) – a story is covered by every Test issue linked to it. Output: `uncovered`, `covered` lists.
3b. **Similarity (optional, embedding model)** – stories and tests are embedded; for each story the unlinked tests above the match threshold are kept as *Tests not linked* (top 3). They are shown with a one-click Link button and given to the AI as context.
4. **Gap analysis** (AI, batched e.g. 8 stories per call, `AI_CONCURRENCY` calls at a time) – for each story the model receives the story text, acceptance criteria and the titles + steps of its existing tests, and returns:
   - `criteria`: for each acceptance criterion `covered`, `partial` or `missing`, and the tests that check it,
   - `coverage_score` 0–100 and `missing_scenarios` (what is not tested and why it matters),
   - `suggested_tests`: structured test cases for the missing scenarios.
   The app finds and numbers the criteria itself (`criteria.rs`: field or section of the description; lists, tables,
   Given/When/Then) and works the score out from the verdicts (1, ½, 0). The AI's own `coverage_score` counts only when it judged
   fewer than half of them. Tests the story does not have are removed from the answer.
5. **Classify** – each requirement gets a group: *No test* (nothing linked), *Tests not linked* (nothing linked, but similar tests found), *Weakly covered* (score < `COVERAGE_WEAK_BELOW`, default 60), *Partly covered* (between the thresholds), *Well covered* (score ≥ `COVERAGE_GOOD_FROM`, default 85), or *Not analysed* when the AI call failed and there is no earlier result. A story the AI failed on keeps the result of the earlier analysis (`earlier_result`, *Earlier result* in the table); when the AI answers for no story at all, the run fails and the last report stays.
   Results are cached per story under a fingerprint of the exact AI input (story, tests, similar tests, model, instructions;
   the AI-written brief is left out so it does not invalidate everything). Unchanged stories re-use the cached result; only new or
   changed stories go to the AI. Results are written after each batch, so cancelled or crashed runs resume. The run reports its
   stage and counts to a `Tracker` that the UI polls (`/progress`); cancel stops new batches and abandons in-flight ones.
6. **Report** – JSON + Markdown: totals, counts per group, stories ordered most urgent first, gaps per story and the test cases that could be added.
7. **Drafts** – with embeddings, suggestions too similar to an existing test, an earlier draft or each other are skipped and listed in the report.
    every suggested test becomes a draft (`status = draft`) in SQLite, de-duplicated against existing test titles and earlier drafts.
8. **Publish** – for approved drafts, when the user confirms (with `AUTO_PUBLISH=true` new drafts are approved without a review; nothing is created by itself):
   - create an issue of type `Test` with description (preconditions + numbered steps/expected results), labels `ai-generated` plus the configured labels,
   - link it to the story with the configured link type (`Tests` for Xray, `Relates` otherwise),
   - store the new key on the draft (prevents double creation).

### Field review (`review.rs`)

1. Fetch the issues:
   - stories and bugs (the requirement types);
   - NCR types (`ncr_types`);
   - tests.
2. Collect the vocabulary:
   - components from `/project/{key}/components`;
   - priorities from `/priority`;
   - severities from the setting, the connection, or the values in use;
   - labels in use, most used first.
3. Build one block per issue: its current values and a short description. A test's block also has
   its linked stories and up to 3 candidate stories, found by word overlap.
4. Re-use the cached review of an issue when its fingerprint is unchanged. The fingerprint covers
   the prompt, the vocabulary and the block.
5. Send the remaining blocks in batches of 8 (in parallel), with JSON output.
6. Check every suggestion, or drop it. It must be:
   - one of the allowed values (spelled as Jira has it);
   - actually a change;
   - a link only for tests, and only to a real story;
   - severity only when a severity field is set, and only for bugs or NCRs;
   - at least 50% confidence.
7. Replace the project's open suggestions. A value the user already dismissed or applied is not
   offered again.
8. Apply: `PUT /issue/{key}` with `components`, `priority`, `labels`, or the severity field (first
   `{"value": …}` for a select list, then the plain value for a text field). A link uses `issueLink`.
   Dry run changes nothing.

### NCRs as knowledge (`ncr.rs`)

1. `fetch_ncrs`: `project = KEY AND issuetype in (ncr_types) ORDER BY created DESC`, all statuses,
   up to 1000. Extra fields from `ncr_fields` are resolved by name through `/rest/api/2/field` (once)
   and read into `Issue.details`; `Issue.done` comes from the status category. NCRs that are also
   requirements (NCR type in the story types) are left out here.
2. Brief: one line per NCR (newest 150: key, status, severity, summary, components, first detail)
   is added to the brief input; the model returns `known_problems`, which go into the context of
   every gap-analysis batch.
3. `relate(stories, ncrs)`: an NCR scores 1000 for a story it is linked to (either side), else the
   number of shared significant words (4+ letters, stop words out, crude stemming) plus 1 for a
   shared component; it needs 3 words, or 2 when components do not disagree. Each NCR goes only to
   its best-scoring stories; each story keeps its top 3. The story prompt gets a "Related
   non-conformance reports" section (description and details clipped), asking for a regression
   test per NCR that names the NCR key. Stories without related NCRs keep the same prompt, so their
   cached results stay valid.
4. Report `ncr`: total/open, per component counts by severity, NCRs without a linked test (open
   first, with matched stories), the brief's known problems; each requirement row has `related_ncrs`.

### NCR verification (`verify.rs`)

Resolved NCRs (status category done). Without AI: linked tests (either side), similar unlinked
tests (`ncr::score`), recurrences (later NCRs and bugs, created after the resolution date, score ≥ 4
and ≥ 2 shared title words, or linked), no linked non-test issue, empty verification fields. With
AI (`VERIFY_SYSTEM`, 6 NCRs per request, cached per NCR as `verify:KEY`): root cause clear/vague/
missing, corrective action concrete/vague/missing, addresses the root cause, and a verification test
when none is linked (saved as a draft covering the NCR). The result is stored as setting
`verify:{project}`; manual marks live in `ncr_marks` and are merged on read (`with_marks`), which
also sets the state: recurred > verified > weak_action > no_test > unconfirmed.

### Release regression set (`release.rs`)

Fix-version stories (`fixVersion = "V"`), all requirements of every status, tests and NCRs.
Must: tests of release stories. Should/could: tests of other stories sharing a component, scored
by story priority and the component's NCR weight (severity × 2 when open); tier should when
priority ≥ High or NCR weight ≥ 4. Tests linked to NCRs in those components: should. JQL per tier
and CSV export.

### Tests that may need updating (`stale.rs`)

`story_text` keeps each story's text (summary, description, acceptance criteria) and hash. A changed
hash stores the previous text and the change time (Jira's `updated`). Linked tests whose `updated` is
older are listed with a line diff, unless reviewed for that hash (`test_reviews`). The story prompt
gets the diff, so the AI names tests that no longer match.

### Traceability (`traceability.rs`)

`rust_xlsxwriter` workbook: Summary, Requirements, Tests, NCRs; frozen header, filters, links to
`/browse/KEY` when a Jira address is set.

### Drafts export (`export.rs`)

CSV: one row per step, the test's fields on its first row, grouped by TCID (Xray / Zephyr test case
importer layout), with a BOM for Excel. Excel: *Test cases* (row per test) and *Steps* (the CSV
layout), written with the traceability sheet helper.

### Publishing steps and versions (`publisher.rs`)

`JiraApi::create_test` sends `fixVersions`; on 400 the fields Jira names in `errors`
(priority, fixVersions) are left out and the create is retried once. `add_test_steps` writes
Xray Server/DC steps (`PUT /rest/raven/1.0/api/test/{key}/step`) or Zephyr Squad steps
(`POST /rest/zapi/latest/teststep/{issueId}`); in auto mode the API is probed once on the first new
test. When steps were written, the description is replaced by one without the steps table. The
story fix versions come from one `key in (…)` search (Jira refuses such a list when one of the issues was
deleted: `JiraClient::search` leaves out the ones its message names and asks again; a test whose story is
gone gets a warning instead of a version). The fix version choice (`publish_with`,
`versions_for`) is `story-next` (default: the story's versions that Jira has not released; when all
of them are released, `next_unreleased`: the unreleased version with the earliest release date, else
the first unreleased one in Jira's order; the project's versions are read once per publish), `story`
(the story's as they are), empty (none) or a version name. Results per test: fix_versions, steps,
warnings; a note on the draft records them.

### Test repository (`repository.rs`)

Folders are a setting `folders:{project}` (list of folders with parent, map test → folder; at most
500 folders, 6 levels), changed through one tagged `Change`. They are not data of an analysis, so a
project reset keeps them; they travel in the knowledge file as `test_folders` and an import only adds
folders and places tests that have none. `suggest` builds them without the AI: one per component,
large ones divided by epic. `edit_test` compares the values the page was opened with (`was`,
`steps_were`) with Jira and refuses on a difference; fields are written one by one, so a refusal in
between is reported with what was saved. Labels starting with *obsol* mark a test as obsolete:
`coverage_map`, linked tests, sprint, sign-off, chain, release lines and test sets leave it out.

`edit_tests` applies one `Many` to up to 50 tests, read by key just before; the page sends more in
parts of 20. `merge_tests` writes steps, stories, test sets, the *Duplicate* link (else *Relates*, else
none) and the label, in this order: the label comes last, so a refusal in between leaves both tests in
use, and `done` / `failed` tell how far it came.

**Change with AI (`ai_edit.rs`)** takes the test as it is on the page (with unsaved changes) and one
message, and returns the whole changed test. The server keeps nothing: the page has the conversation
(`repState.talk`), sends the last messages along and saves through `edit_test` like a change made by
hand. What the answer leaves out stays (`Merge`, `revised_steps`), other quotes or spaces are not a
change (`quiet`), and the list of changes is computed. `from` says for each step which one it was, so
the step editor (`stepEditor(…, track)`) can show the old text below a step and put it back. The test
keeps its language. A test published from a standard that may not be sent is refused. Preconditions
are part of it only when Jira has a text field for them (`JiraApi::precondition_text`).

`ai_edit_many` does the same for up to `MANY` tests in one question (more when their texts are longer
than `ROOM`). It reads the tests from Jira itself and returns `was` and `steps_were`, so the page can
save each one through `edit_test`. The answer starts with `checked`: for every test the words the message
concerns, so that a small model does not overlook any. A test is in `same` only when it was checked and
nothing in it changes; one the answer forgot is in `failed`. The page asks two questions at a time and saves one test
after the other. A changed story counts as handled only after *Compare with the story*.

### Test sets (`testsets.rs`)

Set type: `test_set_type` matched against the project's issue types, else a type named like
"test set". Members: `JiraApi::test_set_tests` (Xray Server/DC raven API, probed once; `None` →
the set's links to tests); `change_test_set` adds/removes through Xray or links. Grouping: tests
bucketed by the component of their stories, ≤80 per AI call, cached per chunk fingerprint
(`GROUP_VERSION`). The AI's groups become *add* suggestions (when it names an existing set),
*new_set* (≥2 tests, not 80% inside one set) and *remove* (misplaced). A smoke set and an NCR
regression set are added by rule. Saved as setting `testsets:{project}`; statuses
(open/applied/dismissed) carry over to identical suggestions.

### Missing stories (`stories.rs`)

Evidence: tests that neither test nor link to a non-bug requirement, and bugs/NCRs linked to no
story. Each is compared with the stories (embeddings when configured, else Dice word overlap,
`limits()`); a close match counts as *covered*. The rest are grouped greedily (`GROUP_SIZE`,
`MAX_GROUPS`) and named by the AI in chunks of `GROUPS_PER_CALL` (`NAME_SYSTEM`); a group the AI
says an existing story covers is dropped. Epics are read in chunks of `EPICS_PER_CALL`
(`EPIC_SYSTEM`): a gap is kept only if its quote really appears in the epic description and no
story is within the duplicate threshold. Gap ids are fingerprints, so statuses
(open/drafted/published/dismissed) survive a re-run. Saved as setting `stories:{project}`.
Drafting (`STORY_SYSTEM`) gets the evidence, the epic and its sibling stories and house-style
examples; `check_draft` flags criteria without a *Then*, vague words, criteria without evidence and
near-duplicate stories. The draft schema requires every field and at least one criterion; an answer
without criteria or user story is asked again once. Saved drafts whose fields hold the rest of the
answer (`','description':…`) are repaired when read (`repair_draft`). Publishing creates the story type (first non-bug requirement type) with
label `documented-behaviour`, `set_epic` (Cloud: `parent`; Server: *Epic Link*), the AC field via
`set_text` when configured, and links to every evidence issue; dry run writes nothing.

The checklist (`CATEGORY_SYSTEM`) runs in the same job: up to `CHECK_COMPONENTS` components with
≥2 stories (or the whole project when nothing has components), `COMPONENTS_PER_CALL` per request,
each with its stories and up to 40 NCRs, bugs and tests. A gap needs a category from `CATEGORIES`,
a known component, and only keys from that component's items; confidence comes from the number of
keys (none = low), and a near-copy of a story drops it. Gaps sent from specifications (`spec`) are
kept by "Find again" whatever their status.

Splitting: `NAME_SYSTEM` asks for one capability per story and may return `parts` (one title per feature) for a
group that covers several; `STORY_SYSTEM` can return `split` the same way. `POST …/stories/{id}/split`
(`propose_split`, `SPLIT_SYSTEM`, hints from `parts`/`draft.split`) is a proposal only: the evidence is
normalised so that each key is in at least one part (unknown keys dropped, left-over items to the part
sharing most words, a part without items gets the closest one). `SPLIT_SYSTEM` defines a story as one
feature (tool, command, screen, panel, report, setting), keeps only cases and options of that feature
together, names families ("Draw shapes") as the group, has a worked example and a self-check on
titles with "and", commas or plural family words; earlier `parts` are passed as a hint only. `POST …/stories/{id}/split/apply {group, epic, stories}`
(`apply_split`, 2 or more parts – `MAX_SPLIT` (60) is only a size cap; an item may back several parts) inserts child gaps after the parent (`gap_id(keys, "split:{id}:{title}")`,
`split_from`, `group`, epic) and marks the parent `split` with `split_into`; "Find again" keeps
children and split parents. `POST …/stories/{id}/unsplit` removes the children and their own splits, unless one of them is
drafted or published. `POST …/stories/{id}/merge {with, title}` (`merge_split`) merges two open
stories of the same split into `id` (evidence union, behaviours joined, the given title); with only two left it undoes
the split and gives the original gap the chosen title. *Find again* keeps the `epic` of an open gap when the new
search finds none for it (Epic grouping). `check_draft` also flags summaries listing ≥3 features and drafts the AI sees as ≥2
stories. `Knowledge::story_rules` (*Story conventions*) goes to naming, splitting and drafting
only (`story_rules_text`), not to `system_text`, so it re-analyses nothing.

### Epic grouping (`epics.rs`)

`suggest_epics` collects stories with no parent epic (not bugs, epics or NCRs; open ones first, at
most 300) and open or drafted missing-story gaps with no epic (ref `gap:{id}`, their split group as a
hint). They go to the AI in chunks of 50 with the project's epics (`EPIC_GROUP_SYSTEM`) and the new
epics proposed in earlier chunks, so names stay the same. Each item gets an existing epic key or a new
epic name; a new epic needs at least two items. Groups are stored under `epicgroups:{project}`
(id `e` + fingerprint of the target); a new suggestion keeps applied and dismissed groups.
`apply_epic_group` takes the ticked items and the (edited) name: a new epic is created with
`create_epic` (on Server also the *Epic Name* field), stories get `set_epic` (a failure is a
warning, not an abort) and gaps get the epic in the gap and its draft (`set_gap_epics`), used when
it is published. A drafted gap is described to the AI by its draft too (user story, description, first
acceptance criteria). Dry run returns what would happen and writes nothing.

### Specifications (`specs.rs`)

**Reading** (`specread/`). `extract` turns a file into `Block`s (heading, paragraph, list item, row), `requirements` turns the
blocks into a `Reading`: the requirements, and what was left out with the reason (`Why`). No AI is used.

- `word.rs`: `document.xml` with `numbering.xml` and `styles.xml`, so bullets and automatic numbers are there as Word shows them;
  tables go to `table.rs`; deleted text of tracked changes, the table of contents, headers and footers are left out.
- `named_xls.rs`: files that only have the name of a spreadsheet: web pages (Jira's Excel export), the XML of Excel 2003, text.
- `pdf.rs`: letters with their places (`pdf-extract`, in `spawn_blocking`, panics caught) become lines; tables come from ruled lines
  or from columns below a header; lines repeated at the top or bottom of the pages are the header or footer; a paragraph or
  a table goes on over the end of a page.
- `table.rs`: rows of spreadsheets (`calamine`), CSV files, Word, PDF and Confluence tables. The header is searched below title
  rows and says which column is what. A table without one is a card (name | value) or loose text.
- Text that is not UTF-8 is read as Windows-1254 (`encoding_rs`).

`requirements` takes IDs in the ways documents write them (`id_of`), dotted numbers with a modal verb, sentences with a modal verb
(English and Turkish), and bullets of a requirement that ends in ":". Each knows where its ID comes from (`Named`: the document, the
number of its place, or none). Saved per project as setting `specs:{project}` (at most `MAX_DOCS`, `MAX_REQS` each, and `MAX_LEFT` left-out
parts; the file is not kept).

**Versions and changes by hand** (`specdoc.rs`). `merge(old, new)` matches requirements with an ID by the ID, the others by equal or
nearly equal text (`alike`), so each keeps its number (`last` is the highest one given), result, stories and flags as long as its text is the same;
a changed one becomes `unchecked` and keeps the old text in `was`. `put_changes` stores what is new, changed and removed. `similar` finds
the document that a file with another name probably replaces. Changes by hand (`hand`: edit, split, merge, add) are operations with the text they
were made from; `merge` applies them again to the new version when that text is still there and counts the others as `lost`. When ids change,
`follow_requirements` renames them in the plan. A result set by the user has `how: manual` (the check's result waits in `ai`). A check writes its
results only to requirements whose text is still the same, so what the user does during a check stays. While a job works on a document
(`Tracker::about`), uploading its new version answers 409.
 `check_spec` embeds requirements and stories (or Dice words), sends each
non-ignored requirement with its `CANDIDATES` nearest stories to the AI in chunks of `REQS_PER_CALL`
(`SPEC_SYSTEM`, cached by fingerprint), keeps only candidate keys, turns a "covered" without keys
into "missing", and falls back to the similarity thresholds where the AI did not answer
(`how: similarity`). Tests come from `coverage_map` of the covering stories. `spec_to_gap` makes
one Missing-stories gap (`source: spec`, evidence `kind: spec`, partly covering stories in `near`);
publishing it skips linking those IDs, lists them in the Evidence section and marks the
requirements covered by the new story (`how: created`). `specs_xlsx` writes Summary and
Requirements sheets, and the stories and tests of the plans (`Plan::rows`). `story_gap_summary` feeds the portfolio.

**From Confluence** (`confluence.rs`, `Analyzer::add_page`): `page_ref` reads a page address (`pageId=`,
`/spaces/…/pages/{id}`, `/display/{space}/{title}`, short links `/x/…`) and accepts only addresses under the Confluence in the
settings, so its token goes nowhere else. Data Center / Server (Bearer token): `GET /rest/api/content/{id}?expand=body.view,version`,
and level by level `…/{id}/child/page` (the `descendant` resource there returns comments only). Cloud (Jira's email and token):
`GET /wiki/api/v2/pages/{id}?body-format=view` and `…/pages/{id}/descendants`. The rendered view is used rather than the storage
format: it holds the text of macros and included pages. `html_blocks` turns it into headings, paragraphs and tables (a table whose
header names a requirement or ID column is read like a spreadsheet), leaving out tables of contents. At most `MOST_PAGES` pages.
The document's id comes from the page id, so a renamed page stays the same document; `source.versions` holds the version of every
page, which `page_changes` compares.

Prompt redaction (`privacy.rs`) keeps `password: …` style masking on one line, so it can no longer
swallow the next line of a prompt.

### Feedback on drafts (`feedback.rs`)

A draft is named `test:<id>`, `story:<gap>` or `plan:<document>:<item>`. `POST …/feedback {on, text}`
brings the draft into one form (`of_test`, `of_gap`, `of_plan_story`), asks the AI for the whole new
version, and merges it over the old one (`Merge`): an empty field keeps the old text unless the answer
names it in `cleared`, unknown priorities and types are not taken, a criterion that stayed keeps its id
(tests point to it) and its evidence, and texts that differ only in quotes stay (`quiet`). The change
list is computed (`align`, `differences`), never taken from the answer. The version is saved only when
the draft still is what the AI got (409 otherwise), and its status goes back to `draft`.

Table `draft_feedback` keeps each message with the versions before and after; undo writes `before` back
and marks the message `undone`. The bug dialog (`POST …/bugs/feedback`) stores nothing: the page holds
the versions. `remember` items are offered only; `POST …/feedback/remember` adds one to a list of the
project knowledge. The list `application` goes only into prompts it shares a word with
(`Knowledge::application_text`), so a new fact re-analyses the stories it concerns and no others.

### From a specification to Jira (`specplan.rs`)

Setting `specplan:{project}:{doc}` holds the `Plan` of a document: epics, stories with criteria, tests, test sets, and the notes of
each step. Items have short ids (`s1`, `c2`, `t3`, `e4`, `g-…`) and a status: planned → draft → approved / rejected → created.
Every change goes through `change_plan` (read, change, save in one go), so a run and an edit do not overwrite each other.

`run_spec_plan(steps, only)` runs any of `check`, `stories`, `tests`, `e2e`, `groups` under the job `specs:{project}`:

- **stories**: `group_requirements` asks for story titles with requirement ids (`REQS_PER_CALL` each). Requirements left out are
  asked for again while that helps; what is still left becomes a story of its own. Then the stories are written, `WRITE_PER_CALL` at a time.
  Requirements with a draft under Missing stories are skipped.
- **tests**: `TESTS_PER_CALL` stories per request, numbered criteria in the prompt; criteria without a test are asked for once more.
  Stories in Jira that cover a requirement but have no test are included. `mark_similar` compares with Jira's tests.
- **e2e**: up to `JOURNEY_STORIES` stories per request; a journey needs two stories. Untouched drafts are replaced.
- **groups** (`regroup`, no AI): test sets by epic or section, smoke, end-to-end, regression (High and Highest, and end-to-end).

Answers are cached by fingerprint, and each one is saved when it arrives, so a cancelled run keeps its work. Names in answers are matched
loosely (`requirements_named`, `stories_named`). A step without any answer fails with the reason; one with some notes what is missing.

Stories and tests keep the texts they were written from (`from`); `outdated` compares them with the document, also for those in Jira.
`still_fits` accepts the new text and, for a story in Jira, marks the requirement covered by it. `plan_picked` puts one story of picked
requirements into the plan. `estimate_spec_plan` counts the requests of the steps (a lower and an upper bound) without asking the AI; the time comes from
the pace of the last run (`specplan_pace`).

`create_spec_plan` holds one write guard for the whole run: epics → stories (`stories::create_story`, label `from-specification`) →
tests (rows in the table of drafts, then `publish_now`, linked to every story through `SuggestedTest::also_covers`) → test sets.
Each key is saved at once. A test waits when one of its stories could not be created, and three refusals in a row end the run.

### Standards (`standards/`)

A standard is a library entry of the whole app (`standards`: metadata, chapters, notices, markings; `standard_items`: one row per clause,
table, figure or definition). What a project uses of it is a row in `standard_use` (`Use`: ways, chapters, exceptions, designed tests, questions).
The file is kept beside the database (`{db}-standards/{id}.pdf`), not in it. When a standard is removed, its drafts that are not in Jira go
with it as far as the user chooses (`leftover`); drafts a newer edition has taken over stay. Drafts whose standard is gone are named under To review and Documents.

- **Reading** (`page` → `layout` → `tables` → `read`): a PDF is read with `hayro` as words, ruled lines and drawings at their places. Repeated
  headers and footers are removed (they give name and marking), turned pages are read upright, tables are built from their lines and continued over pages, numbers are
  checked against the table of contents and the bookmarks. `notices` say what the reader is unsure about. `other` reads Word, web pages, Markdown, plain text
  (`specread::outline`, also memos with page heads such as RFCs), and Excel or CSV as tables or as lists of requirements. Where a document says that only words in capitals
  bind (`Wording::capitals`), "should" and "may" in small letters are no rules; "must" and "shall" always are. A catalog of controls writes its requirements as
  commands (`Wording::commands`: "Enforce …", many clauses start with one and few say "shall"); there the discussion, guidance and references below a control hold no rules.
- **The standard's own tests** (`checks`): `find` looks for chapters with test methods (an abstract test suite, "Determination of conformance") and pairs their items with
  clauses by an annex number (`C.5.1.2` tests `5.1.2`), a line "Requirement: …" or the numbers in the text; fewer than three pairs count as chance. Such an item keeps the numbers in
  `Item::checks` and has no rules itself. `of` reads its conditions, steps and result from their labels.
- **Correction**: a corrected item keeps a print of what was read (`Item::was`). A new reading keeps the correction where the document still says the same
  (`compare::keep_corrections`), and the scope, tests and questions follow their items (`follow_items`).
- **Sending**: `Standard::may_send(chapter)` is asked by every prompt that could contain text of a standard: design, pictures, chat on drafts, clauses for
  other prompts, learning from edits (`Store::may_tell`). A marking (`LOCKED`) locks a document until someone permits it by name; another file has to be permitted again.
- **Design** (`design`, `work`): the same item always gives the same tests, each with a key (`table:TABLE I|values|`), so a second run only adds what is missing and a rejected draft does not
  return. Values that are not listed are made from listed ones and checked against the list; combinations are pairwise. The AI gets clauses in groups (`RULES_SYSTEM`)
  and returns tests per clause; unknown clause names are dropped. A clause goes with the one above it, those it names, and the standard's own test for it (`clause_text`); without the AI
  that test is taken as it is (`given|1`) instead of the templates. Mandatory rules no test
  names are asked for a second time, then named in the note.
- **The standard as a whole** (`whole`): keys start with `all|`. `told` picks the outline and the general texts that may be sent (scope, purpose, conformance, general rules, how chapters
  begin), `overview` keeps what the AI made of them in `Use::overview` with its aspects, and `waiting` lists the aspects without tests, together with descriptive clauses that have no
  rule. `fixed` makes the tests that need no AI; `linked` combines tables only where a message uses them. These tests do not count for single clauses in the matrix, are
  kept when a clause is designed again, and are only replaced with `whole: "again"`.
- **Clauses in prompts** (`cite`): clauses named by number, codes (also with wildcards), then words weighted by rarity; at most 5 clauses and 2,600 characters.
- **Conformance** (`matrix`): state per clause from the drafts, the issue keys and the last run (`tracking`); `tests_fit` accepts a changed clause for its tests. `compare` pairs the items of two editions by number, title and text.

`static/demo/XS-4100A.pdf`, `XS-4100B.pdf` and `tests/files/XS-7700.pdf` are made up (`scripts/sample-standard.py`).

### Project knowledge (`knowledge.rs`)

Setting `knowledge:{project}`: `brief` (the user's fields; null = follow the AI), `ai_brief` (the
AI's last brief), `dismissed` (AI versions the user chose not to take), `glossary`, `rules`,
`out_of_scope`, `environment`, `answers` and `questions` (open, answered, dismissed). Not removed by
a project reset.

- `run_tracked` saves the AI's brief and uses the merged brief (`effective_brief`).
- `Knowledge::system_text` (rules, out of scope, environment, answers without stories) is part of the
  gap system prompt, so it is in every story's cache fingerprint; `Knowledge::story_text` (glossary
  terms the story mentions as a word, answers about the story) is part of the story prompt only.
  Drafting a missing story gets `text_for` the gap.
- Questions (`QUESTION_SYSTEM`): after the report is saved, stage `Questions`; the stories in report
  order, 60 per request, at most 4 requests, 5 questions each, cached. Questions similar (Dice ≥ 0.6
  on words) to answered or dismissed ones are dropped, at most 12 stay open; id = `q` + hash of the
  normalised text. Failures only log.
- Likely answers (`options`): `choices.rs` reads them under any name and in any form (objects, letters,
  one text). Open questions without any go into one more request (`LIKELY_SYSTEM`, answer
  `LikelyAnswers`), with the texts of their first two stories; cached when all of them got answers.
- Answer with `comment`: `JiraApi::add_comment` on the question's stories (labels in Turkish when the
  output language is Turkish), skipped in dry run; Jira errors become warnings, the answer is kept.
- Rejections: `POST /api/drafts/{id}/reject {reason, note}` (codes in `REJECT_REASONS`) stores
  `{draft, covers, title, reason, note, at}` in `rejections` (at most 500) and writes the reason as
  the draft's note; reopening removes it. `story_text` lists the story's rejected tests, so only that
  story's fingerprint changes. `LESSON_SYSTEM` gets the rejections (duplicates only with a note) and
  the rules the team has or turned down; proposals are kept in `lessons` (open, accepted, dismissed),
  learned after an analysis when 3 new non-duplicate reasons came in, or via
  `POST …/knowledge/lessons/learn`. Accepted rules go to the list `test_rules`, part of the system
  text.
- Corrections: `PUT /api/drafts/{id}` calls `note_edit`, which keeps `{draft, covers, before, after}`
  in `edits` (at most 300): `before` is the AI's first version, as one line (`test_line`); an edit
  back to it removes the entry; labels, components and test data do not count. The lesson prompt
  gets them as "AI → team" pairs, and they count towards the 3 new signals.
- Export/import: see `sharing.rs` below.

### Shared project knowledge (`sharing.rs`)
The knowledge goes to the team as a file; nothing is written to Jira (sharing through a Jira project
property, 0.43 and 0.44, is gone; `jira_log` no longer offers Undo for its old `shared_knowledge`
entries). The shareable part (`normal`: brief fields, glossary, rules, test and story rules, out of
scope, environment, answers; malformed entries dropped) is exported by `knowledge_file` as
`{format: "jira-test-assistant-knowledge", version: 2, project, exported_at, exported_by,
app_version, hash, seen, brief, glossary, …}`: the knowledge at the top as in version 1, so older apps
still import it. `exported_by` is `JiraApi::me` (read only, 5 s at most). `hash` is the fingerprint
of the canonical JSON (key order ignored); `seen` lists the fingerprints of the versions this one comes
from, newest first. The setting `knowledge-exchange:{project}` keeps the last 20 versions exported or
imported (`snapshots`: hash, knowledge, how, by) and the last export and import.

`read_file` checks a file (format, at most `MAX_ITEMS` per list). `common` finds the version both
come from: the first of the file's `seen` that is among your snapshots. `merge3(base, mine, theirs)`
matches entries by glossary term, answer id or text: removed on one side and unchanged on the other
→ removed; changed on one side → that change; changed on both → yours; added → kept; without a base
nothing is removed; with base = yours the result is theirs (replace). `Merged` counts and lists each
change (`{what, list, label, mine, theirs}`) for the preview. `import_preview` gives both outcomes
(merge and replace) without changing anything; `import_file` applies one, keeps the file's version as
a snapshot and returns the knowledge view. `knowledge_view` carries `sharing`
(`exchange_status`: last export and import, `unshared` when your version is none of the snapshots).
Routes: `GET /api/projects/{key}/knowledge/export`, `POST …/knowledge/import`
`{data, mode: preview|merge|replace}`.

### Products and projects (`portfolio/`)
- **Model** (`mod.rs`): setting `portfolio:map` with `Item`s (id, kind product or project, Jira project,
  components, basis, customer, family) and `Relation`s (`uses` a version, `makes`). A pinned project
  nothing was said about is an item of its own. `family.rs` groups items by family and derives relations of
  kind `variant` from it: each member to the first one by id. They are not stored.
- **Reading** (`read.rs`): one search per Jira project for stories, tests, NCRs, bugs and executions, kept
  as a `Side` under `portfolio:side:<item>` with the runs and the links to other projects.
  Three projects are read side by side; `polite.rs` still limits the requests of all of them together.
  Tests linked with a story from other Jira projects are added (`Analyzer::add_linked_tests`, also used by the
  analysis, traceability and regression), and the last executions of up to three such projects are read for their
  results (`Ran::elsewhere`). `World::load` leaves those out that belong to another item of the map: how a
  product's test went there says nothing about the project.
  Stories, NCRs and bugs that were cancelled, rejected or closed as a duplicate are left out (`is_dropped`).
  `Side::needs` are the stories, or the requirements of the specifications if `basis` says so or there are no
  stories; `Side::offers` are the stories.
- **Comparison** (`compare.rs`): every need is one question, whatever number of products its project uses: a
  `Target` is an item with all products it `uses`, or with one product it `makes` or one variant. `is_open` says which
  needs to ask about: those without a result, or whose text or matched capability has changed (by the hashes in
  `Match`). When a product has something new (`Fit::offered` keeps the hash of every capability), a need that is not
  provided is asked again only if the new text is among its candidates (`Open::IfNews`). The same holds for a `Fit` that is not `wide`:
  what an earlier version left open was not looked for by the list of all titles (see *Glance*). Manual results stay until
  the text of the need changes, and what one product provides is not looked for in the others. Results are kept per relation
  under `portfolio:fit:<from>><to>`, for variants `portfolio:fit:<from>>~<to>`; a product that a need does not concern
  has the status `elsewhere`, which no figure counts (`World::concerned`).
- **Repeat** (`forget_answers`): the answers of the AI are kept by the text of the question (`analysis_cache`), so a repeat first deletes those of
  its projects; joint results and conflicts of requests are judged again too, unless a person decided them (`judge_together`, `judge_requests`).
  `portfolio:repeat` remembers what is being repeated: one that was cancelled goes on with the answers it has got, for a day.
- **Candidates** (`near.rs`): at most 8 capabilities of all products together, and the linked ones. The embedding
  model and the weighted words (`Words`: rare words count more, in all their forms) take turns, as each finds what the other one
  misses; without an embedding model the words alone do it. Sentences that many texts of a project share are left
  out (`lean`), and of a long capability only the passages about the need are shown (`passages`).
- **Glance** (`glance.rs`): similar words do not find what a project calls by the names of its own field ("assembly area" is a shape on
  the map). So `GLANCE_SYSTEM` gets the titles of all that the products of a project can do, numbered `C1`…, and 40 needs per request, and names up to 5 likely
  capabilities per need. They join the candidates (`near::with_named`), and the question below decides with their full text; as they are not
  alike in words, a match with them gets the second look as well. Needs with the same products share a list; projects with fewer than 20 needs to ask about
  share a request (`groups`), and a list of more than 40,000 tokens or a third of the context window (12,000 where that is not known) is asked about in parts, each need with each part. It is a short check: `Work::Checks`. A need that is open only for
  what is new gets a list of just that, and is compared only if something on it is likely (`Asked::sure`). Without an answer the needs are compared
  with what has similar words, and `Fit::offered` stays as it was, so that the next comparison asks again (`Target::unsure`).
- **Terms** (`terms.rs`): the glossary of the project, then those of the products it uses. The terms a need mentions, in any form of their words, are told
  with it, and their meaning counts as part of its title for the similar words and the embedding. `Match::terms` keeps them: a need is stale
  when one of its terms is new or means something else. Terms from standards are not used here.
- **Question** (`judge.rs`): `NEED_SYSTEM` asks what has to be done in general words first (`act`), then which capability comes
  closest and whether it does the same act (`alike`, `alike_is`), then for the capabilities with a quote, the delta and its type, and the verdict last, so that the model decides after it has looked. What separates partial from missing is what the
  project has to build: the rest, or the act itself. A name the product does not know is no reason for missing. `Target::meant` finds the
  capabilities an answer means by key, title or quote; "covered" or "partial" by none that was shown is no answer, and neither is
  "missing" next to "it does the same", so the need stays `check`; a match although the closest one does something else is looked at again.
  Of a missing need, `Match::seen` keeps what the AI was shown, for the page of the requirement, and `Match::asked` how it was asked: raising
  `ASKED` has what is missing compared again. `proof.rs` checks the quotes; a match without one, or with a text that
  is not alike, is asked once more with the named capabilities only (`DOUBT_SYSTEM`). Still without a quote it is
  `how: unproven`, which stands as `check` and is not asked again until a text changes. The same text word for word is
  a match without the AI (`how: same`). A need that takes several products is `partial` for each (`how: shared`), and
  the result for all of them is kept as a `Joint`. Without an answer a match is `how: similarity`;
  `Match::standing` makes that `check`, and it counts neither as covered nor as a use (`Stand::used`).
  A capability that is not finished makes covered `unfinished`, one after the version in use makes it `later`.
- **Finished or not** (`ready.rs`): a `Rule` per map (`Map::available`) and optionally per item (`Item::available`): `jira` (category Done or a
  released version), `status`, `version` (of the user's choice) or `always`. It is applied when a `Side` is loaded (`Side::follow`), so what is stored
  stays as Jira said it and a new rule needs neither Jira nor the AI. `waits_for` says what a capability lacks (`status` or `version`),
  `World::usage` counts why capabilities are not in use, `World::overlooked` finds products where Jira calls nothing done although the names
  of the statuses sound finished. `POST /api/portfolio/available/preview` counts with a rule that is not saved.
- **Whole answers**: some models leave out every field that the schema does not call required, whatever the instructions
  say. `ask_about` therefore calls all of them required (`Entries::each_whole`), and an answer without a reason
  (`Numbered::is_bare`: no act and no capability) is asked again. Still bare, it is no answer: "To be checked".
- **Products behind products**: `Map::through` derives relations of kind `through` (never stored) by following `uses`, the
  shortest way first, without the item itself. After the comparison with the products used directly,
  `compare_through` asks about what is still missing in all of them. Its results are kept under the same key as
  others, `how: through` stands as `check`; a decision by hand counts like any other. `World::stand_through` adds them.
- **Long texts**: a story is compared with up to `read::MAX_BODY` characters; of a longer one the acceptance criteria are
  kept. The hash is of the whole text. `Match::asked` tells which results came from the first 1500 characters only.
- **Shorter requests**: `alike_together` puts needs with the same capabilities next to each other, and `written` describes
  a capability that several needs of a request have once (`Capabilities of several needs`); the need then has its key
  and "above". What an answer is kept by is still the whole text of its need (`Entry::text`), whatever the request held.
  Most of the time goes into what the AI writes, so what makes it answer twice costs most: after an answer that
  left out entries, `Learned::most` lets fewer go into the next requests of the run. Diagnostics counts them (`LEFT_OUT`, `ENDED`).
- **Step by step** (`steps.rs`): the comparison of one requirement as it was asked, with the texts read again, as they are
  not kept. It writes no result.
- **Requests to the AI** (`ask.rs`): `ask_about` puts the entries of all projects into the same requests (20 needs or
  30,000 tokens), sends `ai_concurrency` at once, asks equal texts once, and keeps each answer by itself, so a cancelled
  run costs nothing twice. The same is used for products together and conflicts.
- **Products together** (`joint.rs`): needs that two or more products cover partly and none covers fully, where the
  comparison did not say so itself (results by hand, or a product that was added later), are judged with the parts of all
  of them (`JOINT_SYSTEM`), kept under `portfolio:joint:<item>`.
  A verdict holds while its fingerprint does (the need, the capabilities and the deltas of each product);
  `World::whole` puts it over the best single result. `delta_state` derives open / implemented / tested from the
  story and the project's own tests; it is not stored.
- **Requests** (`compare.rs`): needs that a product does not cover are grouped by similarity (`portfolio:asks:<product>`), and so are
  the stories that the first variant does not have (`portfolio:asks:~<family>`). `requests.rs` groups what no product of an
  item provides over all products as well (`portfolio:asks:*`): `World::repeated` lists the groups of two or more items.
- **The same requirement in several projects** (`Analyzer::group_alike`): titles are the same when their weighted words are (`near::SAME`), or, with
  an embedding model, above the threshold for duplicates, or halfway to it with at least `near::HALF_SAME` words in common. A group holds only
  titles that are all like each other, so chains of similar titles do not grow together. The weights come from the titles of all items.
- **One requirement** (`requirement.rs`): `World::requirement` puts together all there is about one need: per product the `Match` it is based on
  (how, quote, date), the capabilities, the tests with their results and which of them decide, the NCRs and bugs, the drafts and
  `also`, needs of other items with the same text or capability. No AI, no Jira.
- **Test drafts for deltas** (`delta_tests.rs`): `POST /api/portfolio/items/{id}/tests` runs as a Portfolio job. A question per need holds its text, what the
  products provide, the delta, tests of the products (two with steps) and the tests and drafts the project has; `Test:` says what is to be
  tested. Asked through `ask_about` like the comparison, six needs per request, with the project's knowledge and house style. The drafts are
  linked with the story of the need, so a requirement of a document needs one.
- **Conflicts** (`requests.rs`): `World::subjects` puts together what several projects need of the same capability
  of a product, or of the same thing it lacks, when at least one of them needs it otherwise than it is. The AI judges each subject once
  (`CLASH_SYSTEM`: same, strictest or conflict); a `Clash` is kept under `portfolio:clashes:<product>` by the
  fingerprint of the texts and deltas, so a change asks again; equal texts are `same` without the AI. `settled`: the user found that it is none.
- **Version in use** (`views.rs`): `Stand::coming` holds the capabilities that are not finished or only in a later version than the
  one the project uses. They are not `in_use`, their tests are in the scope's `coming` instead of `tests`, and the pages mark
  them with … or ↑. `Relation::since` is the day since when the version applies: set to today when it is changed in the app, or as entered.
  `Ran::day` is the day of a run; a test that passed before `since` is `repeat` (`outcome`): not passed, not failed, and
  effort left. The day is asked from Xray only for passed tests where a relation has `since` (`Analyzer::date_results`).
- **Test effort** (`effort.rs`): derived from the test scope and the minutes per test in `portfolio:effort`.
- **Similar projects** (`alike.rs`): two needs correspond when they use the same capability or are in the same group of `portfolio:asks:*`;
  of several, the one with the most similar text. No AI, no Jira.
- **Customers**: put together in the page from the overview, the releases and the requests (`renderCustomer`).
- **Views** (`views.rs`, `family.rs`): `World` loads everything once and derives the pages from it, without
  Jira or the AI: overview, needs with the test scope, capabilities, families and impact. `reach` follows a
  capability through products that use other products. `export.rs` writes the Excel files and the section
  of the status report.
- **General picture** (`picture.rs`): what the pages open with, as figures only. `tested` counts the
  requirements (with the tests of the products that cover them) or capabilities by result, `groups_in_short`
  gives the groups per product with `troubled` (capabilities with an open NCR, a bug or a failed test), and
  `reach` adds the rows of the impact up per product. The summaries by area and variant are added up in the
  page from the lists it has anyway (`needsSummary`, `familySummary`, `impactSummary`). Rule: no issue keys on
  these pages; they are in the lists behind them.
- **Colors** (`--f-*`): one blue ramp for what products provide (in the product, later, partly), orange for not in the
  product, violet to be checked, grey for project-specific and not compared. Green and red are only for test results (`TST`).
- **Map** (`mapModel`, `relationMap`): two columns, products and what uses them; relations within a column are
  arcs at its outer side. `mapModel` puts families or customers together (as one entry from `MAP_FOLD`
  relations on), merges the relations of a folded entry (`sumFit`), orders each side in turn by the mean place of
  its neighbours and keeps the order with the fewest crossings. The longer side is stacked, the other one is
  placed as near to its lines as its order allows. Heights are known before drawing; widths follow a
  `ResizeObserver`. The entries are buttons, the lines an SVG behind them. `reach` walks the relations of an
  entry in both directions; `MAP.only` keeps the relations it found.
- **Pages with many items** (`pfMany`: over 14 items or 20 relations): long lists are drawn a page at a time.
  `comparePf` asks before 50 or more AI requests (`per_request` in the overview).
- **Capability groups** (`groups.rs`): the group of a capability is its `area`: the component or epic of the
  story, or, when the product has groups of its own (`portfolio:groups:<item>`: names, descriptions and the
  group of each capability by id), that one. `World::load` puts it in, so every page and export uses the same.
  The AI is asked in two steps: 3 to 12 groups from up to 400 capabilities spread over the product, then the
  group of each capability, 40 per request. The groups are numbered (G1, G2, …) and the answer is a number;
  `meant` also takes the name, with marks, a description or a small difference. A group that does not exist is
  reported, not kept as "none". When no capability was assigned, the job fails with the reason and the earlier
  groups stay. Answers are cached, so a cancelled run continues. Products with
  groups get only new capabilities assigned, unless they are grouped again; what was edited in the meantime
  stays. `groups_view` calls a product `weak` when Jira gives it fewer than 2 or more than 20 parts, or leaves
  more than a third of the capabilities without one; the page then offers the grouping.
- **Trend** (`trend.rs`): `refresh_portfolio` (every reading and comparison, by hand or at night) ends with
  `note_trend`: a `Point` with today's figures for each item read in the last 20 hours, under
  `portfolio:trend:<item>`. Every day is kept for 100 days, then the first of each calendar week. `view` compares
  the last point with the one on or before the day asked for (the oldest day there is, if none is that old),
  adds up counts and never averages percentages, and leaves out items without a point from then.
- **Baselines** (`baseline.rs`): `portfolio:baselines:<item>` lists them, `portfolio:baseline:<item>:<n>` holds
  the rows of `needs_view` with the hash of each text. `changes` matches by ID, then, for a document imported again,
  by hash. The AI words a delta differently each time, so another wording counts only if the
  requirement changed.
- **Every night** (`nightly_pass`, from the scheduler loop): once per window (`auto_analyze_from`/`to`, else
  22:00–06:00), or when the last one is over 30 hours old. `portfolio:auto` keeps when it last worked and was last
  tried; a night in which no item could be read is tried again after an hour. With `compare`, `Which::known` limits it to
  relations with a result.
- **Scope of the report** (`scope.rs`): `scope_of` turns `customer:…`, `family:…`, `product:…` or `project:…` into
  item ids; `lead::narrow` cuts the data of the report down to them.
- **Routes** (`server/portfolio.rs`): one background job at a time (`portfolio:`). The only write to Jira
  is a test execution (`create_execution_in`), which the page asks to confirm and dry run respects.

### Test status (`lead.rs`)
Pages over the pinned projects: the Portfolio overview (`loadPortfolio`, with `/api/lead/releases` for *Next releases*) and Portfolio → Releases and testing.
- **Status** reads only the store, one row per item of the Portfolio: its `Facts` (`World::facts`: stories,
  tests, results, open NCRs and bugs of its `Side`; else those of the latest analysis), the history summaries
  (latest, previous, trend), what waits (`needs_work`), the last NCR verification and draft counts.
  `project_health` turns these into risk / watch / good / unknown by `Limits` (setting `status_limits`, changed with
  `PUT /api/portfolio/limits`). Its reasons are ordered: what decides the level first, then what is only
  worth knowing (a few open NCRs or failed tests), so that not every project is one to watch.
- **Releases**: for each pinned project, its unreleased versions due within `lead_release_days` (or
  overdue, or undated with work in them), one `fixVersion = …` search each. `release_status` splits the
  issues into stories, tests, plans, executions and sets, and judges coverage from the latest report's
  rows (falling back to test links when there is no report; `analysed` says which). `Kinds` says what the issue
  types are: NCRs, bugs, epics and sub-tasks are not stories. The runs of its executions are then read
  (`execution_runs`, 6 at a time, at most 60, through the Jira read cache so the test plans re-use them)
  and added by `with_runs`: each execution gets its counts, the release their sum (`runs`), failed runs
  become a reason (a risk within `RELEASE_RISK_DAYS`), and runs not done yet within those days too.
- **Summary** (page only): five figures (all buttons) and *Needs your attention* (`needsAttention`; most urgent
  first). The table of the projects is on the Projects page (`renderProjects`): the figures of the comparison from
  `/api/portfolio`, the status from `/api/lead/portfolio` and the next release from `/api/lead/releases`, which is
  read in the background.
- **Status report** (`status_markdown`): *Summary* and *Needs attention* first, then Projects,
  Releases coming up (with `release_runs_words`), Test plans and executions, and Workload as a table.
  The page shows status cells (`🔴 At risk` …) as the app's status chips; the copied Markdown keeps the
  emoji so the colours survive in email, Confluence and Teams. The Excel Releases sheet adds Test runs,
  Passed, Failed and Not run.
- **Team & test runs**: issue types from the settings, else found by name (`detect_plan_types`,
  `detect_execution_types`); one search per project for open ones and those updated in 30 days. Run
  results come from Xray Server / DC (`GET /rest/raven/1.0/api/testexec/{key}/test`, `JiraApi::execution_runs`),
  6 at a time; a 404 switches the lookup off for that client.
- **Team**: setting `team` (`[{id, name, role}]`, at most 100, `GET/PUT /api/team`). Members are matched
  to work by `assignee_id` (Cloud accountId, Server user name), else by display name. Users are found with
  `GET /rest/api/2/user/search` (`query=` on Cloud, active Atlassian accounts only; `username=` on
  Server), via `GET /api/jira/users?q=` (2+ characters). `POST /api/projects/{key}/issues/{issue}/assign`
  checks the issue belongs to the project, honours dry run, does `PUT /rest/api/2/issue/{key}/assignee`
  (`accountId` or `name`, null for nobody) through the audit log, and drops the cached plans.
- **Report between analyses** (`since.rs`): a test that the app creates for a story or links with it (or whose link is
  undone) is entered into the stored report at once: the row, its criteria and score, the totals and the summary the
  overviews read. `since` on a row names these tests. No AI request; the next analysis replaces it.
- **What waits** (`lead::waiting`, `/api/waiting`): from the cached test plans and releases; `App::plans_changed` drops
  that cache after every change of an execution.
- **Next step** (`nextStep` in the page): one line above the page after an action, closed when another page opens.
- **Dates** (`lead::target_date`, `lead::retarget`): Jira due date, else the first planned end
  field found (`jira::END_DATE_FIELDS`, read in every search as `Issue.end_date`), else the lead's own
  date (setting `plan_dates`, key → YYYY-MM-DD, at most 5000, `PUT /api/projects/{key}/issues/{issue}/date`),
  else the earliest release date of its fix versions. Items keep `jira_due`, `end_date`,
  `release_date` / `release_name` and `my_date`, so a new own date is applied to the cached lists in
  place (and in the page by `retargetLocal`) without reading Jira again.
- Plans, executions and test sets are listed newest created first (`lead::newest_first`: created
  time, then the key number); the Portfolio can switch to groups by due date.
- Releases and plans are cached in memory for 5 minutes per set of projects and analysis timestamps
  (a new analysis or saved settings read them again).
- **Status report** (`status_markdown`, `status_xlsx`) combines the three.
- The page: the **Dashboard** (`renderDashboard`) puts the three together in the browser: figures,
  `needsAttention` (ranked items from releases, plans, runs and project health, each with one
  action), the 14-day agenda and a card per project. **Releases** (`renderReleases`) and **Team & test
  runs** (`renderPlans`: people cards from `workload`, items grouped by due date) work from the same
  cached data. An execution opens on its own page (`openExec`).

### Execution & NCR tracking (`tracking.rs`)
Two pages (*Test runs*, *NCRs*) for one project over a period (`days`, 1–365). `execution_stats` sums the run
counts of the test executions `test_plans_since` returns (open ones and those updated in the period,
optionally one fix version), with the pass rate (pass / (pass + fail)), the executed share and the
failing tests: `JiraApi::execution_runs` returns each run's test key with its status. `ncr_stats`
works from all the project's NCRs (created / resolved dates): opened, closed, average time to close,
a weekly opened-vs-closed trend (4–13 weeks), open NCRs by severity and age, and verification: the
manual marks (`ncr_marks`) count at once, the other states come from the last verification check.
It also lists every open NCR (`open_list`, oldest first) and the resolved ones not marked verified
(`to_verify`, with the last check's state). `execution_detail` reads one execution: its runs (or
its linked tests when there are no results), the tests' details in batches of 100, the defects /
NCRs linked to them, and each test's result in the other recent executions
(`recent_runs_except`), from which `exec_row` marks new failures and fixes. `create_retest` makes a
new execution with the chosen tests in the same fix versions (`create_execution_in`).

`about_failing` says of each failing test what is to do (`after_failures`, below) and whether it is to be run again in an open execution
already (`again_in`, from `test_plans_since`). `execution_detail` gives each test its stories and, from the report, whether its story changed.

### What a test execution is for (`runs_for.rs`)
`said` reads it from the execution: its sprint when that is not over, the sprint it was planned for in the app (setting `run_for`; Jira is not
changed), its version (the first that is not released), an ended sprint. The sprint comes with every issue (`Issue::sprints`, from the field of
type `gh-sprint`; Data Center gives it as text, `sprints_in`), so it costs no request. `say_what_for` looks at the rest on the page of the test
runs: the stories of their tests (last analysis, else the tests' links) must all be in the same open sprint, else for the same version. Otherwise
`for` stays empty and the page lists them under *Other test runs*.

### Plan a test run (`run_plan.rs`, `server/plan.rs`)
`regression_for(project, Scope)` chooses the tests for a release or a sprint by the same rules. `POST /plan/tests` gives title, stories and last
result of tests that were picked, `POST /plan/split` divides them: stories with a common test form one group unless it is more than a fair share;
the biggest group first, always to who has the least. `POST /plan` creates one execution per entry of `runs` with `create_execution_in`, under one
write guard; what was created before an error is told with it. On the page every way to a run is `openPlan({ src, scope, tests, ncr, into, … })`.

### New Year theme
`applyNewYear` sets `data-newyear` on the page from 15 December to 6 January (local days, checked again when the window is seen) unless `prefs.new_year` is
false. It is a layer over the light and the dark theme: a few colours, the lights (CSS on `#page-head`), the landscape and two canvases. Small flakes are drawn
behind the cards, because over a text they look like the dots of its letters; only a few faint crystals pass in front, below menus and dialogs. It draws 25
times a second, wipes only the places of the flakes, and stops while the window is hidden or the system asks for less motion.

### Interface language (`static/i18n/tr.js`)
The page is written in English. `prefs.lang` (en | tr) picks the interface language; a small
translator in the page swaps every text node and the title / placeholder / aria-label attributes as
they are added (a `MutationObserver`), using the dictionary: exact texts first, then patterns for
text with numbers or names, then known prefixes ("Could not read Jira: …") and text made of known
parts ("a · b", "label (3)", "3 things"). The English text is kept per node, so switching back needs
no reload. Jira data and AI output pass through unchanged, and `translate="no"` marks what must stay:
the walk skips those parts whole (`T_FILTER`), and translations are remembered per text (`T_MEMO`,
emptied when the language changes), so a redraw costs no pattern matching.

Long lists are drawn a page at a time (`pagedList`: the coverage report and field suggestions 200
rows, the drafts 25 stories) with *Show more* / *Show all*; `dataSearch` filters the data, not the
rows on the page, and a redraw keeps how many were shown.
The lead status report's Markdown is translated line by line (`trMd`) before it is shown or copied.

### Errors of Jira and Confluence (`trouble.rs`)

Every answer that is not what was asked for becomes a `Refused` with a `Kind` (token, CAPTCHA, web page
instead of data, access, missing, limited, down, refused, no host, no answer, slow, certificate, broken).
`Reached::reached` does it for a request without an answer, `json_of` for the answer. A 2xx answer that is
not JSON is a sign-in page, not data. The raw answer goes to the log only; `said` keeps Jira's own reasons
(`errorMessages`, `errors`, `message`) and drops HTML.

- Two wordings: `Display` for pages ("enter a new one in Settings → Jira") and `for_test` for connection
  tests, with the path and status as a last line for an administrator. No code looks for "401" in a text.
- `general()` = the connection itself fails. Then the context ("Jira search failed") says nothing and
  is left out, and functions that explain a missing thing otherwise (no boards, no such execution) return the
  error instead.
- The API answers 502 with the text, so 500 stays a fault of this app.
- Connection tests run in `polite::quick`: two tries and short waits.
- `settings::jira_start` (and `jiraStart` on the page) shortens the address of a page to the start address. A context
  path of the server's own stays.
- On the page: `errorBox` adds a button when the text names a part of Settings. A read that failed is never
  kept as "nothing there". The app also starts without the list of projects.

### Jira rate limits (`polite.rs`)
`JiraClient` and `XrayCloud` send every request through a `Gate`: a semaphore of 6 requests in
flight, and on 429 / 503 a shared pause (`Retry-After`, else a doubling back-off from 2 s, at most
60 s) before trying again, up to 7 tries; a request whose body cannot be cloned is sent once. In
`lead_data` each project's last good releases / test plans are kept (`{what}:project:{key}` in
`lead_cache`); when a project cannot be read they are shown under `stale` with the time they were read,
and `jira_error_text` puts the error in a few words.

### Statuses and versions as the team means them (`reading.rs`)
`Reading` (setting `reading`) holds four rules: `closed` (NCRs and bugs), `released`, `order` and `cancelled`. An empty `by` is "never chosen" and
reads like the default; only then `hints` points out what looks wrong. The rules are applied in one place, `Cached::with_rules`: every issue and
version that leaves the cache has `done`, `released` and `place` by the rules, and what Jira said in `done_in_jira` and `marked`. Both steps can
be repeated without a further effect. Searches ask Jira with `not_done(…)`: where a rule names statuses, open NCRs and bugs cannot be found by
`statusCategory`, so all of them are read and sorted out afterwards. What the Portfolio stores of versions stays as Jira said it and gets the rules when it
is loaded (`World::read_by`).

The preview needs no Jira either: with each complete reading of a project a `Tally` is kept (`reading_tally:<PROJECT>`), the number of issues per kind,
status and resolution, and the versions. `Tally::figures` counts by any rules. `GET /api/reading` gives rules, tallies and figures,
`POST /api/reading/preview` the figures by rules that are not saved, `POST /api/reading/projects/{key}` reads one project's tally, and
`PUT /api/reading` saves (admin token as for the settings) and says whether the Portfolio must be read again (`closed` and `cancelled`
decide which issues it keeps).

**Pace.** Jira Data Center gives a user a budget of requests that is filled up at a fixed rate and names both in every answer
(`X-RateLimit-Remaining`, `-FillRate`, `-Interval-Seconds`), but often `Retry-After: 0`. When little of it is left, or after a 429,
`Pace` sends one request per interval; without these headers it starts at 0.2 s and doubles while requests are refused. It goes back
to full speed when the budget has recovered or after a run of good answers. A refusal is logged once, not for every request on its way.

### Changing a status (`status_change.rs`)
`expand=transitions.fields` names the fields a change requires, not those a workflow validator asks for. When Jira answers 400 and
names fields of the change's screen (or, else, of the issue's edit screen, `editmeta`), `POST …/issues/{issue}/status` answers
`{needs, said, status}` with nothing changed; the page asks for them (`setStatus`) and sends the change again. They are kept per project
and change (`status-fields:KEY`) and offered from the start afterwards. Fields that are only on the edit screen are written before the change.

### Reading Jira once for several pages (`jira_cache.rs`)
Requests for the same thing at the same time share one read; an answer that was on its way during a change in Jira is not kept.

`build_backends` wraps the Jira client (and the demo) in `Cached`, under `Audited`. It keeps answers
in a map of `key → (read at, ttl, Arc<dyn Any>)`: issue types, versions, components, priorities,
severities, link types, fields, the precondition field, sprints, projects and you for `META_TTL`
(10 min); list searches, execution runs, run dates, test steps and test set members for `READ_TTL`
(90 s). A search by key (`key in (…)` / `key =`) is never kept: it is cheap, and `Audited` reads the
value before a change for Undo with it. Every write clears all but the metadata (comments and user
lookups change no list). `JiraApi::forget` clears everything: the `guard` middleware calls it for a
request with the `X-Jira-Fresh` header (`api(path, {fresh: true})` on every "Read Jira again"),
`lead_data` with `fresh=1`, and `run_job` before an analysis. At most 400 entries: expired ones go
first, then every list. Only answers that succeeded are kept. The sign-off reads its executions' runs
6 at a time (in order), the execution view reads the tests and defects alongside the earlier
executions' results, and the sprint view the linked bugs alongside the last runs.

### Navigation
Three parts: the bar at the top (`header.top`: the places, Jira changes, Settings, language, theme), the menu of the open place
(`nav.side`) and `main.pages`. `PLACES` lists the places with their groups and pages (`[id, name, what it is for]`); a page has one
name, used in the menu, the head, links and texts. There are no tabs over pages: one menu level, and inside a page at most one row
of views (`seg`) for the same item. `showTab(name)` shows a page and loads it (`TAB_LOAD`); `menuTo(page)` opens the page itself,
without the item that was open on it. A project has nine pages in three groups without titles, the Portfolio five.

**Names of pages.** `showTab` takes the name of a page or of a view of a page. `VIEWS` says to which page of the menu a view belongs
(`signoff`, `sprint`, `finished` and `compare` to *Overview*, `specs` and `standards` to *Documents*, `stories` and `epics` to *Stories*, `links` to *Check
Jira data*; of the Portfolio `lead-report` to *Overview*, `lead-family` and `lead-customers` to *Projects*, `lead-requests` and `lead-impact` to *Products*); `menuOf` marks its entry, and `headWords` shows the way to it. `MOVED` has the names of pages that are gone, with what is chosen on the page
that shows it now. `pageFor(name)` is the one place that knows all names: links, notifications (`notices::job_name`), kept spots and
`openProject(key, name)` go through it, so a name is never dropped (a test in `notices.rs` checks this). A document is shown when one is open,
otherwise the list; a family or customer when one is chosen, otherwise *Projects* grouped by them. `productBar` draws the three views of *Products*
and keeps the product when the view changes (`productOf`, `PRODUCT_VIEW`). `viewBar` draws the views of a page. Some views share a section: `SECTION` maps a name to its section, `VIEW` sets which half is shown.

**Way back.** A click first keeps where it happened (`CLICKED = spot()`: page, project, item, filters, scroll position). When it opens
something else, `leave()` adds that spot to `SPOTS` and an entry to the browser history; `popstate` goes back to it (`goTo`), so the
button *Back*, the mouse and the keyboard do the same. Code that opens an item without `showTab` calls `leave()` and `drawHead()` itself.
`headWords()` gives the title and the way to it (*Portfolio › Projects › …*).

**Head of a page** (`drawHead`): Back, the way, the title, what the page is for, when Jira was read (`setRead(page, at, again)`) and the
text behind **Help** (`HELP`). `setCount(page, n)` puts the number of open items on the menu entry.

**Rules for actions.** The first actions of an entry are buttons with words, the rest is under *More ▾* (`actions(items, {show})`);
there is no menu behind a sign alone. A row that shows something opens it wherever it is clicked (`opens(go)`), and has a button or
link for the keyboard. A figure that opens a page has *›*, a link to Jira *↗* (`a.jk`), a button that asks first ends in *…*.

**One page, one headline, one list, one next step.** What is not needed to decide what to do goes into the details of a row, a
tooltip, *Filter* or a closed section at the end. A list is a `table.lines` with one `tbody.ln` per entry: `lineRow(id, cells, details,
{text, cls})` draws the line and opens the details (`facts([[label, value]])`) on a click; what is open stays open when the list is drawn
again. `lineName(key, title)` is the first cell. Above a list there is one toolbar: `pickOne(value, [[value, label, n]], on, label)` for the
filter used most, the search, and `filters(id, set, …controls)` for the rest, where `set` is the number shown on the button. New figures
need a reason to be on the page itself. `#side-btn` hides the menu (kept in the browser); below 900 px it opens it.

**Settings** are one form and some cards (`.set-sec`, `.set-card`), of which `filterSettings` shows the page in `SETSEC`, or
everything that matches the search. The pages are in `PLACES.settings`; `SETTINGS_FORM` has their sections. A setting has one line of
help (`help`); the rest is behind "Read more" (`more`). `when` shows a setting or a section only with certain values of another one (what is
hidden is still saved); `fold` is a closed section that says how many of its values differ from the usual one (`d`). "Save settings" can be
used once `collect()` differs from what was read. What was entered stays when another page is opened (`setDirty`) until it is saved. A text
that names a page ("Settings → Speed and limits") gets a button to it in error messages (`settingsOf`), so use the exact name.

**From the story to the release** (`chain.rs`, `GET /api/projects/{key}/stories/{id}/chain`): the tests of a story with their last
results, the NCRs and bugs linked with it or with its tests (`by`: the test that found it), and its fix versions with the days left. It is read
from Jira when a story is opened in a list of stories (`chainBox`), kept for a minute, and cleared after a change.

**NCRs** (`ncrView`): the list comes from the tracking data, the findings from `GET …/verify`; both are joined per NCR.

`loadProject` is the start page of a project (see below). It reads `GET /api/overview?project=KEY`, which also answers for a project that is not pinned. `folds(foldRow(…))` are lines that open; a
finished job is one line (`jobRow`). The start page is `prefs.mode` (engineer: Home, lead: Portfolio). Below 900 px the menu opens
over the page (`.side-open`).

### What is in work in a project (`in_work.rs`, `server/work.rs`)
A project has no order of its own: sprints and releases go on side by side, and a story of a sprint is often one of a release. So the overview has two lists
that are not added up. Its three parts are requests of their own (`/work/sprints`, `/work/releases`, `/work/documents`), so the page is there at once and an
error in one leaves the others.

- **Sprints**: the active ones of `sprint_list`, each read as its page does (`sprint_view`), 3 at a time and 8 at most; more are named only. `sprint_row` counts each test once
  and names the release more than half of the stories are for.
- **Releases**: what the Portfolio reads (`lead_data_of("releases")`), so opening one after the other reads Jira once. Versions without a date count as well: of more than 3, one
  query (`fixVersion in unreleasedVersions() AND updated >= -30d`) puts those with changes first. `changed_at` is the latest change of the issues that were read
  anyway; a release without one in 30 days is `quiet`. The other unreleased versions are named (`other_releases`), not read.
- `needs` decides what is shown open; the page folds the rest into one line. The words are in `prjNeeds`.
- What was read is kept for `LEAD_CACHE_SECS` in `lead_cache` (`work:…`), as long as `JiraApi::changes()` is the same: it counts what the app changed in Jira
  and every "read again" (`forget`).

"Also waiting" is `todo()` without what the rows above say already.

### Where a document stands (`steps.rs`)
The six steps of a specification or a standard are worked out in one place, for the overview and for the page of the document: `of_standard` from the
conformance matrix, `of_spec` from the plan and the rows of the requirements (`spec_way`). A `Way` has the steps (`n` of `of`, `done`), the step it is at (the first one not
done), and `now`: what can be done, as names the page has words and buttons for (`wayDo`). Steps are no gates: `now` can hold "review" and "add" at once.
Drafting is the exception, as each kind needs the one before: one of check, stories, tests.

`state_now` gives the state of a clause or requirement from the results of its tests; what passed for an earlier text is `check`, not `passed`. A document is
finished when all six steps are done. A standard counts as in work when chapters of it apply, or when it was imported in the last 30 days and nobody has chosen them yet;
an edition that another one took over (`Use::replaced`) does not.

The results come from `results_of` (`last_results` and the open test executions) and are kept like the lists above. On the page `readWay` asks again when
the document or its plan was read anew, and `openWay(document, step)` opens a document at a step from anywhere.

### AI tasks on every page (`GET /api/jobs`)
Everything with a `Tracker` in `App::jobs` is listed, of all projects, with the names of `notices::job_name`. The page asks every 4 seconds while something
runs, every 45 seconds otherwise, and right after a request that started a task (status 202). A task that was seen running and has ended stays
at the top until the list is opened. The small window does not ask.

### Home: your work now (`my_work.rs`)
`GET /api/my-work` goes by the test executions that `/api/waiting` reads (`lead_data_of("plans")`): the open ones assigned to you with tests to
run, and the failed tests of your executions that wait in no open one. Only for these the tests and their NCRs and bugs are read
(`after_failures`): two requests, and the run dates where one is resolved. An entry per NCR or bug, with its tests.

### Home: news (`news.rs`)
`Jira::news` searches the issues updated in the period with `expand=changelog` and their comments; `parse_news`
keeps edits of the fields that matter (`FieldEdit`) and comments. `GET /api/news?days=&own=&fresh=` gives, for the pinned
projects, `items` (events, `acts`, level) and `mine` (open issues assigned to you). `item` turns the events of one issue into
**acts**, the next steps, from its kind, the user, and what the app knows (`Known`: analysed stories with their
tests, stale tests, drafts, verified NCRs): each has a page it opens, a level (3 now, 2 next, 1 good to
know) and a reason. Done is a time per issue (`news_done` in the settings table, `POST /api/news/done {marks}`): events up to it are
hidden, a later one brings the issue back. Your own changes are left out unless `own`. One project that cannot be read
is named in `problems`; the others are shown.

### One Jira write per project
`Store::begin_write(project, what)` returns a guard that holds the project until it is dropped; a
second call fails with `store::Busy`, which `ApiError` (and `story_error`, the epic routes) turn into
409 *Still busy in Jira for …*. It is taken before anything is read, by `publisher::publish_with`,
`publish_missing_story`, `apply_epic_group`, the regression test execution and new test sets, so a
double click or two windows cannot create the same issues twice. The guard lives in the store (one
per database), so tests with their own in-memory store do not hold each other up. The drafts page
publishes in requests of 5 `draft_ids`, up to `max_publish_per_run` (in `/api/config`), with a
progress card.

### Possible duplicates (`audit::duplicates`)
From the Jira log: issues `created` with the same project, type and summary (case and spaces
ignored, the fix version left out) and the same linked issues (from `linked` rows, both sides). A
group's id is the fingerprint of its keys; *Handled* stores it under
`jira-log:dismissed-duplicates`, so a new copy makes a new group. `GET /api/jira-log/duplicates`,
`POST /api/jira-log/duplicates/{id}/dismiss`.

### When Jira, Xray or the AI fails

- **A failure is not remembered as an answer** (`kept.rs`). The field list, whether Xray is installed and which steps API the
  server has are kept only when Jira answered; parallel callers share one read. "Read Jira again" forgets them.
- **Xray is there or not**: asked at `/rest/raven/1.0/api/settings/teststatuses` (404 = not installed). With Xray installed, an
  execution whose results cannot be read is an error of that execution: the pages name it, and nothing is written to the
  description or linked as a stand-in. Lists are read in pages (`page`, `limit`), so large executions and test sets are complete.
- **An issue whose answer was lost** (`audit.rs`, `create_once`): when the connection drops or Jira answers 5xx to a create, the
  issue may exist. The app looks for one of the same type and summary created since then, and before the next try of the same
  issue it looks again. Issues the app already knows are not taken for it.
- **Accepting a suggestion** (`review::accept`) starts from the issue as it is now: a label or component added since the check
  stays; a priority or severity somebody changed is shown with its new value and asks again.
- **Automatic analysis** (`schedule::resting`): a run that was cancelled or used up its token budget is not repeated before the
  interval has passed, a failed one not before an hour.
- **A crash in a job** ends that job as failed (`EndJob`); locks go on working (`sync.rs`).
- **Saved settings of another version** (`settings::usable`) cost only the settings that cannot be read: they are named in
  Settings, and a copy is kept under `ui_settings_unused`.

### Read limits
`analyzer::MAX_REQUIREMENTS` (2000) stories and `MAX_TESTS` (5000) tests are read per project;
`limit_warnings` adds a warning to the analysis and a note to missing stories when a limit is
reached.

### Xray Cloud (`xray_cloud.rs`)
On Jira Cloud with an Xray API key (`xray_client_id`, secret `xray_client_secret`, `xray_cloud_url`),
`JiraClient` talks to Xray's GraphQL API (`/api/v2/authenticate`, then `/api/v2/graphql` with a bearer
token cached for 20 h). Xray names issues by Jira id, looked up in batches with `key in (…)`. Used for
test steps (`addTestStep`, with data), test set members (`getTestSet`, `addTestsToTestSet`,
`removeTestsFromTestSet`), run results (`getTestExecution.testRuns`) and adding tests to executions
(`addTestsToTestExecution`).

### Changes in Jira (`audit.rs`)
`Audited` wraps the `JiraApi` built for the app: reads pass through, every successful write
(create, steps, link, field, comment, test set, tests added to an execution) is logged in `jira_log`
(project, issue, action, detail). Publishing, suggestions, NCR comments, test sets and test executions
are all covered without each caller logging. Kept when a project is reset.

Since 0.39 a write that can be reversed also stores how (`jira_log.undo`, JSON): for a field change
`Audited` reads the issue first and keeps the old and new value (`field_undo`; nothing when the old
priority or severity was empty, or nothing changed); a link keeps both keys and the type (undo:
`unlink`, which finds the link id in the issue's `issuelinks` and deletes it; an unlink stores a
re-link); an epic or assignee change keeps the old one (`set_epic("")` takes an issue out of its
epic); a test set change keeps only the tests that really were added or removed. `audit::undo`
first reads the issue and refuses with `ChangedSince` (409) when the field, epic or assignee is no
longer what the app set; it runs through `Audited`, so the undo is logged (and undoable) too.
`POST /api/jira-log/{id}/undo` takes the project's write guard, respects dry run and sets
`undone_at`; created issues are never deleted.

### Where a story stands (`story_state.rs`)
`state(&Facts)` is a pure function with a test for every way: Text (ok, changed, missing) → Tests (ok, check, none) → Run (ok, part, failed, none) → Passed or
Fixed, and `need`, exactly one thing with `act`, the tests, the execution and the NCRs and bugs it is about. Order without a test: review, publish, link,
criteria, ask, draft. With tests: check, retest, report, run, wait, review, publish, nothing. `view` is "now", "wait" or "".

- A failed or blocked test looks at the NCRs and bugs linked with it, else at those of the story. An open one: wait. Resolved after the failure: retest. That is
  so when the fix is not from an earlier day than the run, and the execution was not created after it; what is not known counts as fixed since. Closed before: the
  failure is new again (`report`, with that NCR named).
- `story_states` reads the tests that failed or whose story changed, then the NCRs and bugs, and run dates only for failures with a resolved one. The text of each
  story is compared with the one seen last (`story_seen`), so a change shows without an analysis; `stale::renew` puts the tests to check into the report,
  as the pages of the tests go by it.
- The page has the words (`needWords`), the button (`needAct`) and the chips (`storyChain`) once, for every page that shows a story.

### Sprint and story readiness (`sprints.rs`)
`JiraApi::sprints` reads the project's boards (`/rest/agile/1.0/board?projectKeyOrId=`, kanban
boards skipped) and their sprints (`/board/{id}/sprint`, active and future, and the last three
closed ones, paging to the end); `sprint_list` sorts them active, upcoming, closed (newest first).
`sprint_view` reads the sprint's issues with `sprint = {id} ORDER BY Rank ASC` (or the open stories of
the project, `statusCategory != Done`); bugs and NCRs go to `bugs` (to re-test) before requirement
types are matched, other types are only counted. Per story: its linked tests and their last results
(`recent_runs`), the category and coverage score of the latest report, the open bugs / NCRs linked to
it (read by key in batches of 100), the quick check (`quick_check`: no criteria, under 60 characters,
`VAGUE` words as whole words in English and Turkish, over 12 criteria) and the saved AI check. The
AI's verdict counts while the story's fingerprint (summary, description, criteria) is unchanged; else
the quick check's. `check_readiness` sends one story with the project knowledge to `READINESS_SYSTEM`
(verdict ready / needs_work / not_ready, problems of seven kinds with a question each, at most 8) and
saves it in the `readiness` table (a project reset removes it). The page checks stories one request
at a time. `post_readiness_questions` adds the tester's comment under the write guard.
Routes: `GET /api/projects/{key}/sprints`, `GET …/sprints/{id|open}`, `POST …/readiness/{story}`
(`?force=true`), `POST …/readiness/{story}/comment`.

### Test suite health and automation (`hygiene.rs`)
`test_suite` reads the tests, stories and test sets once (`load_test_sets`) and the runs of the
recent executions (`recent_execution_runs`, shared with `recent_runs`): `histories` gives each test
its results newest first. Checks: no story (`coverage_map`, either link side; the latest report's
`possible_tests` suggest a story), not run (only when results exist; tests from the last 7 days
skipped), failing again (the latest ≥ 2 results failed), flaky (≥ 2 pass/fail changes in the last
6), empty (fewer than 10 letters of description and no steps; `test_steps` is read for at most
`MAX_STEP_READS` tests without a description, and the check is skipped when the tool gives no steps
while most descriptions are empty), titles (`title_problem`), duplicates (`title_key` across the
project, then tests of one story at the duplicate threshold, at least 0.85 with embeddings, 0.8 Dice
without) and the report's stale tests. At most 200 tests per check. `automation_score` adds runs
(×8, up to 5), a set or regression/smoke label (+15), high priority of the test or its story (+15),
3-15 steps (+15; unknown +8), reliably passing (+15) and takes off flaky (−10) or stale (−5); tests
labelled automated are skipped, the top 50 kept. `automation_script` sends the steps, the story's
criteria and the environments to `AUTOMATION_SYSTEM` for one of `FRAMEWORKS`; the result (code
without a Markdown fence, a file name, up to 5 notes) is cached in `analysis_cache` under
`automation:{test}:{framework}` by fingerprint. Routes: `GET /api/projects/{key}/suite`,
`POST …/automation/{test}`.

### Gherkin (`gherkin.rs`)
`steps_body` turns preconditions into Given/And, actions into When/And (data as `using "…"`) and
expected results into Then/And, removing keywords, bullets and full stops the text already has and
lower-casing a capitalised first word (not *I*, *İ* or acronyms). `scenario` adds the title and tags;
`feature` writes one Feature per file with each scenario tagged with its story. The drafts list adds
a `gherkin` field; the export takes `format=feature`. With `test_format = gherkin`
(`JIRA_TEST_FORMAT`) the publisher writes the scenario into the description and calls
`JiraApi::set_cucumber`: on Data Center / Server it sets *Test Type* = Cucumber, *Cucumber Scenario*
and *Cucumber Test Type* = Scenario when the fields exist (found by name) and then removes the
scenario from the description; elsewhere it returns false and the description keeps it. Steps are
not written as test steps then.

### All drafts, all questions, all documents (`gathered.rs`)
**To review** (`loadDrafts`, `drawDrafts`) joins three sources: the table of test drafts (analysis, standards), the plans of the specifications and
the missing stories that were drafted. `GET …/other-drafts` gives the last two as light rows (title, state, a text to search in); the editor of a row
is the one of the page it belongs to (`planStoryRow`, `planTestRow`, `gapRow`), and every change goes to the same endpoint, so the list and the
page always agree. `renderSpecs` and `renderStories` draw the list again when it is the page that is open. A plan test that was sent to Jira is a test
draft too and is listed once. Groups are drawn when they are opened, their rows 25 at a time; with more than 40 rows only the first group is open.
`GET /api/overview` counts the other drafts (`others`) for the menu. `GET …/questions` lists what standards and draft stories leave open, beside the
questions of `knowledge.rs`. `GET …/documents/search?q=` finds requirements and clauses with all words. `GET …/work/documents` has the finished documents
under `done`.

### The page of a release (`signoff.rs`, `sprints.rs`)
`relStatus`, `relStories`, `relRuns` and `relBugs` draw the views of `signoff_report`, read once. Each failed test comes with `need`
(`story_state::after_failures`: `wait`, `retest`, `report`) and `again_in`, the open execution where it waits; issues come with their assignee. The
stories are read when their view is opened: `sprint_view` takes `release:<version>` in place of a sprint, and `storyTable` draws both. `relChecks` has
a line for each criterion; a criterion without one is shown with its own text. `GET …/work/finished` reads the last sprints that ended and the
last released versions (`MOST_FINISHED` each) with the figures of now; the others are only named.

### Requirements and standards of a release (`release_docs.rs`)
`release_documents` counts, for the sign-off, the requirements and clauses that count for a release. It works nothing out itself: the state
of a requirement comes from `spec_way`, that of a clause from the conformance matrix, both through `steps::state_now`, so the page of the
document and the sign-off say the same. A requirement counts when one of its story keys (named by the comparison, created from the plan, or
created from its gap under No story yet) is a story of the release by Fix Version/s. Rows without a story key are counted apart (`without_story`), the others
are `elsewhere`. A standard counts when clauses apply (`standards_in_use`), except where `release_docs:<project>` in the settings lists it for
the version (`PUT …/signoff/standards`). `checks` turns the sums (`Verified`) into two criteria, `requirements` and `clauses`: advisory, unless a
test failed. A project without documents gets neither, and reports kept before 1.11.0 have none (`Counts::of` reads them as `None`).

The report needs the last results of the documents' tests. `signoff_with` takes them as a future and reads them beside the release:
the server passes what the overview keeps (`server/work.rs`, `results`), so a page opened after the overview asks Jira for nothing
more. Read from nothing it is one search more (the project's recent executions) and the runs of those that are not of the release (at most 15); without
documents nothing. Tests: `tests/work.rs` counts the requests.

### The status on one page (`one_page/`)
`content.rs` makes a `Page` (verdict, one sentence, at most eight figures, sections with rows) from the report of a release or from the parts
of the status report; `docx.rs` and `pdf.rs` write it. Its words are made from the figures in both languages, as the reasons kept with a
release are English. The Word file is a zip with the few parts Word needs, written as text. The PDF is written by hand as well: one page with
text, lines and boxes, and Noto Sans (Regular and Bold, a subset with Latin, Greek and Cyrillic letters, 34 KB each, `static/fonts`, OFL)
embedded as Identity-H with a ToUnicode map, so Turkish letters show, print and can be copied. No new library: `flate2` and `ttf-parser` were in the tree
already. A letter the font does not have is a question mark in the PDF; the Word file has every letter. It is always one page: the
number of rows is fixed and `fitted` cuts every text to its column with the widths of the font, for both files. A test fills everything with the longest texts.
Routes: `GET …/signoff?format=docx|pdf`, `GET /api/lead/report?format=docx|pdf&scope=`.

### Release sign-off and burndown (`signoff.rs`)
`signoff_report` reads the issues of the release once (`models::release_jql`: Fix Version/s or
Affects Version/s) and sorts them: bugs and NCRs (by type), executions and plans
(`plan_types_for`), stories (`requirement_types_for`, tests left out; by Fix Version/s only, as
`Issue::affects_only` says). The Portfolio's releases (`lead::release_status`: an open bug in by
Affects Version/s alone is listed as open, not counted as a story), the dates of plans and
executions and the tracking version filter use `Issue::release_versions` (fix, then affects). A story
has tests by the latest report's category (not `no_tests` or `unlinked`), or by a link to a test
when the report does not cover it. The executions' runs are read
newest first; each test keeps its newest result, an older one when the newer run has not started.
Open bugs are those in the release plus those linked to its stories and failing tests; critical is a
severity in the top two of `severity_scale` or a priority of Highest / Blocker / Critical / Urgent / 1.
`criteria` gives seven exit criteria (`done` and `stale` advisory), up to two about documents (above), and `decide` the suggestion:
`no_go` with an open critical bug or NCR, no execution or a pass rate under 80% (`PASS_RATE_FLOOR`), `go`
when every non-advisory criterion is met (pass rate goal `PASS_RATE_GOAL` 95%), else `go_with_risks`.
`sign_off` stores the decision, notes, signer and a copy of the report in `signoffs`; `render`
writes it as Markdown or Jira wiki text, which `post_signoff` adds as a comment (write guard, dry run).
The documents are in `Lang::of(output_language)`: Turkish when `analyzer::is_turkish`, else English.
A report keeps its criteria in English (the UI translates them); `render` works them out again in
Turkish with `criteria_in` from the report's own numbers (`Counts::of`), so a sign-off saved
earlier renders in the language set now.

**Comparing releases**: `in_numbers` reduces the same report to counts and rates (`found` counts the release's own bugs and NCRs,
open or not; "after the release" is by creation date). A number that cannot be known is null, never 0. The page reads each release
once, two at a time, and keeps them until *Read Jira again*.

`burndown` turns each execution's progress into tests left per day from its creation: with Xray run
dates (`JiraApi::run_dates`: `/rest/raven/1.0/testruns?testExecKey=` on Data Center / Server, the
`testRuns` GraphQL query on Cloud) a test counts as done from its run's day; without them, from the
daily snapshots `audit::execution_runs` records in `run_days` each time an execution's runs are
read, carried over between readings. Today always uses the current runs. The plan runs straight
from the total at the start to 0 at the end date (the release date; for one execution
`lead::target_date`: due, end, planned or release date). At most 180 days. Routes:
`GET/POST /api/projects/{key}/signoff`, `GET …/signoff/{id}?format=md|wiki`,
`POST …/signoff/{id}/comment`, `GET …/executions/{exec}/burndown`.

### Running tests and sending results (`runs.rs`)
The tester's results (`Recorded`: status, comment, a result and a note per step) are kept per project,
execution and test in `run_results`, their files in `run_files`; `sent_at` is empty until they are in
the test tool. `run_test` reads the run (`JiraApi::run_detail`; the test's own steps when the run has
none) and gives it as the starting point, with a fingerprint of the steps (`steps_id`) and the result in
Xray at that moment (`base`). `send_results` takes the write guard and goes through the tests one by one:
it reads the run again, refuses when the steps differ from `steps_id`, returns `changed` when the result
is neither `base` nor the one to write (somebody else's; written only when the test is in `replace`),
writes what differs (`update_for`), reads it back, then adds the files as evidence. A file is marked sent
on its own, so sending again after an error adds only what is missing. Sent files are dropped after 30
days.
Xray Server / DC: `GET /rest/raven/1.0/api/testrun?testExecIssueKey&testIssueKey`, `PUT …/testrun/{id}`
with `status`, `comment`, `steps[{id, status, comment}]` and `evidences.add` (base64), the result names
from `…/settings/teststatuses` and `teststepstatuses`, preconditions from `…/test/{key}/preconditions`.
Xray takes no step results for a run with several iterations: there, and for tests without Xray steps, the
step results become lines of the run's comment. Xray Cloud: `getTestRun`, `updateTestRunStep`,
`updateTestRunComment`, `updateTestRunStatus` (last, as Xray works out a result from the steps),
`addEvidenceToTestRun`.
Files (`new_file`): at most 50 MB and at most Jira's own limit (`/rest/api/2/attachment/meta`). Only PNG,
JPEG, GIF and WebP are shown by the app; every other type is sent as a download with `nosniff`, so an
SVG or HTML file never runs as a page of the app. `JiraApi::attach` posts multipart with
`X-Atlassian-Token: no-check`; when the answer is lost it looks for the file on the issue instead of
sending it twice.
Routes: `GET …/executions/{exec}/run`, `GET / PUT / DELETE …/run/{test}`, `POST …/run/{test}/files`,
`POST …/executions/{exec}/send`, `GET / DELETE …/run-files/{id}`, `POST …/attachments/{issue}`.

### Results of automated tests (`junit.rs`)
`parse` reads a JUnit XML file (nested suites, `failure` / `error` / `skipped`, properties, UTF-16) and refuses a damaged one: half a
file would say something else than the whole. `match_cases` looks for keys of the execution's projects in the properties, name and class
(`keys_in`; "WORKSHOP-12" is not "SHOP-12"), then compares names without case, spacing and parameters with the tests' summaries; a summary
two tests share matches nothing. Nothing is kept until the user accepts: `record_results` then writes `Recorded` rows as if the tester had
recorded them (failed when one case failed; steps without a result, as the file does not say which step failed), so sending, conflicts and
dry run are those of `runs.rs`. Xray's own JUnit import is not used: it creates a test for every name it does not know.
Routes: `POST / PUT …/executions/{exec}/results-file`.

### Notifications (`notices.rs`)
`Tracker::when_ended` calls back once when a job ends; `App::new_job` turns that into a `Notice` when the job took `notify_after_s` or
longer (none when the user stopped it). `spawn_ncr_watch` asks every `ncr_watch_minutes` for the open NCRs of the pinned projects updated
since the last look (`Watched`, kept in the setting `ncr_watch`): new and critical ones, and those raised to critical, are announced once.
The first look only learns what is there; a look that failed is made up for by the next one; NCRs created by the app are left out.
The last notices are kept in memory with rising ids; pages poll `GET /api/notices?after=`. A page in the foreground shows a card, one in
the background a notification: in the desktop app through `Updater::notify` (`tauri-plugin-notification`), else with the browser's.

### Diagnostics (`diagnostics/`, `server/diagnostics.rs`)
- **What a job counts** (`progress.rs`): `count(part, what, n)` and `trail(…)` write into the notebook of the job that is running (a
  task-local set by `progress::job`; outside of a job they do nothing). The words are `&'static str`, so no text of a project can get in.
- **The record** (`diagnostics::Run`): `App::new_job` attaches the AI meter to every job and keeps a `Run` when it ends (the last 40, setting
  `diagnostics:runs`): steps, numbers, tokens, and the lines of the log that belong to it. `Run::findings` says in words what is
  unusual, with what to do about it; `verdict` is the worst of them. The findings are also in the `Snapshot` the page polls.
- **The log** (`log.rs`): `log::start` adds a `tracing` layer to the one for the terminal. It keeps warnings and errors of all crates and
  what the app itself says, in memory (1,500 lines) and as JSON lines next to the database, with the job and the request of the page
  (`log::request`, the pattern of its address) they belong to. So a new `tracing::warn!` needs nothing else to show up. `debug!` is kept only
  with detailed recording. A panic is written down by a hook, with its place. The layer must not use the database: it is called while others hold it.
- **The report** (`report.rs`): every text that is not the app's own passes `plain`: addresses, keys, quotes and the names of the user's
  projects are replaced, and of the rest only words that occur in the app's page or its translation, or in a short list of technical words, stay.
  A word that is not known is left out, so a new kind of error can hide too much, but not tell too much. `form` keeps the structure of an AI answer without its values.

### Bug from a failed test (`bugs.rs`)
`steps_of` reads a test's steps from the test tool (`JiraApi::test_steps`: Xray Server / DC
`/rest/raven/1.0/api/test/{key}/step`, both the old `step/data/result` and the newer `fields`
shapes, or Zephyr `teststep`), else from its description (a step table, or a numbered list with
`->` before the expected result). `draft_bug` reads Jira with all requests at once (`tokio::join!`:
test and steps, types, NCR types, execution, versions, severities, priorities, components); a story
linked only from its side is found with `issue in linkedIssues(KEY)` (every story of the project only
if that JQL fails); the look-alike bugs / NCRs are read, and their texts embedded, while the AI writes,
and `timing` (Jira, AI, similar issues, total seconds) is shown under the draft. It sends the test, its steps (the failed one marked),
what the tester saw, the environment (else Project knowledge's), the story (a requirement linked to
the test, from either side) and the project's severities (most severe first, as in field review),
priorities and components to the AI (`BUG_SYSTEM`), with every field of the schema required. The answer is
read by `bug_answer.rs`: other names for the fields ("Steps to Reproduce", `expectedResult`, Turkish ones),
numbers, lists written as text and steps written as objects are taken, and a report written with headings
into the summary or a description is cut into its fields. What the AI still left out comes from the test
(`fill_in`: its steps up to the failed one, that step's expected result, the tester's words); `filled` names
those fields and the dialog asks to check them. Severity, priority and components are matched to Jira's
values (`known_value`: "2 - Major" is "2"); values Jira does not know are dropped.

Severity by issue type (`severity_of_types`, `severity_by_type` in the answer): `JiraApi::severity_field`
reads the type's create screen (`/rest/api/2/issue/createmeta/{project}/issuetypes/{id}` in pages, before
Jira 8.4 `/issue/createmeta?projectKeys=…&expand=projects.issuetypes.fields`) for its values and whether it
is required; `most_severe_first` orders them (numbers from 1, known words, else Jira's order) unless
Settings has the values. A number or text field, or a Jira that does not say, takes any value (`free`) and
offers those in use on the newest 400 bugs / NCRs (numbers: every one from 1). `severity_scale` (sign-off)
takes the same values, but not words found in use: the most severe one may be missing there. The dialog
reads all this while the tester writes (`warm_bug_dialog`, kept by the cache for 10 minutes).

The draft also returns up to 5 bugs / NCRs of the project that look alike (embeddings, else word overlap);
the project's NCR types besides the bug types (`ncr_types`, so a nonconformity can be reported as an
NCR); label suggestions with their reason (`bug_label_suggestions`: labels of the similar issues,
labels on at least 2 bugs / NCRs of the same components, the story's labels that bugs also use,
labels on at least 3 bugs / NCRs; at most 6) and the labels in use (`labels_known`); the project's
versions (unreleased first) and the Affects Version/s to start from: the execution's
`release_versions()` (Fix Version, then Affects Version), else the story's Fix Version
(`affects_from`: "execution" / "story" / "").
`create_bug` takes the write guard, writes the description in wiki markup (steps to reproduce,
expected, actual, environment, "Found by test … in …"), creates the issue with the
labels chosen (`NewBug.labels`; none sent: `found-by-test`; cleaned by `clean_labels`: spaces to
`_`, no duplicates), severity, components and Affects Version/s (Jira's `versions` field) in the same
request (`JiraApi::create_with`), as Jira may require one of them. A field Jira refuses is tried in its
other forms (`severity_forms`: `{"value": …}`, text, number; the one for the field's type first), then left
out and set on the created issue (it may be on the edit screen only), else named in a warning; a 400
creates nothing, so there is never a second issue. The change log lists each field set this way, with its
undo, after the issue. It then links it to the test and story (`Relates` when it
exists, else the test link type) and calls `add_run_defect` (Xray Server / DC: the run from
`/rest/raven/1.0/api/testrun?testExecIssueKey&testIssueKey`, then `POST …/testrun/{id}/defect`,
else `PUT …/testrun/{id}` with `defects.add`). Steps after creating the issue only add warnings.
Routes: `GET /api/projects/{key}/bugs/steps?test=`, `POST …/bugs/draft`, `POST …/bugs`.

### The last result of a test (`last_results.rs`, `run_status.rs`)
`Analyzer::last_results(project, wanted)` is what every page uses that shows how a test went (regression
set, sprint, portfolio, conformance matrix, NCR verification). It starts from the project's recent
executions (`recent_execution_runs`), then asks Xray for its own status of the wanted tests
(`JiraApi::test_statuses`: `GET /rest/raven/1.0/api/test?keys=`, 50 per request). Where a test has no
result here, or one of another kind, that status counts; for failed ones the runs are read as well
(`runs_of_test`: `…/api/test/{key}/testruns`, at most 60 tests), to name the execution. A test of another
project keeps the result it had in this project. Without these endpoints (Cloud, other tools) the executions of up to three other projects
are read instead.

`run_status::kind` says what a status means (pass, fail, todo, executing, other). The names every Xray
has are fixed; the team's own are learned from `…/api/settings/teststatuses`
(`requirementStatusName`: OK, NOK, NOTRUN, UNKNOWN), which `xray_here` asks for once anyway. The
portfolio stores `run_status::plain`, as the meanings are not known after a restart.

Releases (sign-off and the page of releases) use the release's executions instead of the recent ones, plus
those of its test plans that carry no version (`planned`, `plan_executions`). `RecentRuns::tests` gives each
test once, `count_tests` its figures; the counts of a single execution stay those of its runs.

### Regression set: last runs and test executions (`release.rs`)
`recent_runs` reads the results of up to 15 test executions updated in the last 120 days;
`RecentRuns::last` keeps each test's last result (to-do runs do not hide an older one). The executions are taken
newest first by the day they were created. Where a test has different results in several of them, the days of its
runs (`run_dates`) decide, read only for those executions. A test that
did not pass last time is a must. `create_execution` creates the execution (type from the
test plan & execution settings, fix version = the release) and calls `add_tests_to_execution`: Xray on Data
Center (`/rest/raven/1.0/api/testexec/{key}/test`), Xray Cloud, or issue links.

### Drafts: test data, labels, components
`TestStep.data` (Xray's Data column) and `SuggestedTest.labels` / `components` are reviewer-set
(not in the AI schema, and left out of the stored JSON when empty, so cached AI answers stay valid).
Labels are added to `test_labels` on publish; components are set right after the test is created.

### Assignee, test set and suggestions for new tests (`publish_fields.rs`)
`SuggestedTest.assignee` (`JiraUser`) and `test_set` (`TestSetRef`) are reviewer-set too: `None`
means the project's default, an empty id or key means nobody / no set. The defaults are one setting
per project (`new-test-defaults:{project}`), changed in the *Add to Jira* panel. On publish the test
is assigned right after it is linked (`JiraApi::assign`, logged and undoable); the new tests join
their sets after the loop, one `change_test_set` per set, so the audit reads each set once. A
failure is a warning on the created test, never a failed draft.

Suggestions are rules, no AI: `load_sets(project, false)` (sets and members without NCRs) gives the
coverage map; an existing test is *near* the story when it tests the story (weight 3), a story of
the same epic (2), or shares a component, its stories' or its own (1). A label is suggested when it
is on at least half of the story's own tests, or on two near tests carrying 30% of the weight; the
story's labels too when tests in the project use them. A set is suggested when its near tests weigh
3 or more and make up at least half of it (a big catch-all set is not). The assignee is the one of
most of the story's tests, else of 40% of the near weight. `test_labels` are never suggested.
`GET …/new-tests/suggestions` also lists the sets, the people the tests are assigned to (top 15)
and `JiraApi::myself` (5 s timeout) for the pickers.

### Preconditions of new tests (`preconditions.rs`)
In steps mode the publisher hands each test's preconditions to one `Preconditions` per run, after the
steps are written. `test_preconditions` picks the place: `auto` tries the field, then Xray, then
leaves them in the description; `field`, `xray` and `description` use only that place, and an error
in `field` or `xray` mode is a warning that keeps them in the description.

- The field is `JiraApi::precondition_field`: `test_precondition_field` (a `customfield_` id as it
  is, else a name), else the first string field whose name normalises to *precondition(s)* /
  *önkoşul(lar)* / *önşart(lar)*, never an Xray field (`com.xpandit…`). It is looked up once per run
  (`JiraClient::field_list`, cached with the other field ids) and written with `set_text`.
- Xray: the Pre-Condition issue type is the project's type with such a name. Known Pre-Conditions are
  read once per run (`issuetype = "<type>"`, up to 1000, by normalised summary) and joined with the
  stored map `preconditions:{project}` (normalised text → key, at most 500), so a precondition is
  found again even when the summary was cut. Normalised = whitespace collapsed, final `.;:` dropped,
  lower case. A new one gets the first line as summary (120 characters), the full text in
  *Conditions* (or the description) and *Pre-Condition Type* Manual when Jira accepts it
  (`create_precondition`, Data Center / Server only). The association is
  `POST /rest/raven/1.0/api/precondition/{pc}/test`, falling back to the test's *Pre-Conditions
  association with a Test* field; when it fails for a reused key the key is forgotten and a new
  Pre-Condition is created once.
- When the steps or the preconditions moved, the description is written once more without them
  (`description_with`). Creating and associating are in the audit log; the association is not undoable.

Requests: `api()` sends a write only once while the same one is still running (both callers get its answer), and marks its
errors with `request`, so that a failure nobody handles is still shown (`unhandledrejection`). A loop of writes keeps the
project it was started for in a variable: `project()` can change meanwhile. After reading, pages compare it before they draw.
`loadPage` shows why a page could not be loaded, with another try.

Downloads: the page intercepts clicks on export links (a `download` attribute, `blob:` links, `/api/`
paths ending in `.xlsx/.csv/.md` or with `format=`), fetches the file to show progress and the
server's `{"detail"}` on error, then saves it through a `blob:` link. In the desktop app
`on_download` sends every download to the Downloads folder under a free name and calls
`window.appDownloaded({ok, path, file, n})`; *Show in folder* navigates to `/__reveal?n=…`, which
`on_navigation` turns into `reveal_item_in_dir` (only paths the app itself saved) and cancels.

The small window (`src-tauri/src/small.rs`) is the same page with `?small=1&project&exec&test`: `initSmall`
instead of `init`, and `drawSmall` in place of `drawRunMain`, on the same `runState` and routes. The pages
talk to the shell by going to `/__small?do=open|end|close|line|shot`, which `on_navigation` cancels; the
work is done on a thread of its own, because WebView2 waits for ever when a window is made in the event.
`window.desktopApp` (an initialization script) says that this works, and whether pictures can be taken.
The NCR panel is `bugDialog` with another layout. A draft left for later is in `run_reports`, one per test, as
the page had it (`GET / PUT / DELETE …/run/{test}/report`; `reports` in the run overview). Creating the
issue or discarding the result of the test deletes it.
The big window shows only a notice for this execution while the small one is open, so a test is not
written by both; `window.smallClosed(back)` then reads the results again. Closing the window calls
`window.smallLeave()`, which saves what was typed last; after two seconds it is closed anyway.
`do=shot` opens `ms-screenclip:`, hides the window from the picture (`set_content_protected`) and waits
for a new entry in the clipboard, which the page reads. Place and size are in `small-window.json`.

Dialogs: the page never calls the browser's `confirm()` / `prompt()` (the desktop webview shows them
as system boxes). `dialogBox({title, message, ok, cancel, danger, input})` opens a modal `<dialog>`
and resolves to true / false, or to the text entered / null; `ask` and `askText` wrap it, `copyBox`
shows text to copy when the clipboard is not available and `adminHeaders` asks for the admin token.
Each message part is translated whole with `tr1` (marked `translate="no"`, so it is not translated
twice); the title and buttons are translated as they appear. Enter accepts (Ctrl+Enter in a
multi-line field), Esc cancels, an empty required field is refused, and a destructive action
(`danger`) has a red button and starts with the focus on Cancel. A keyboard click on a button in the
first 400 ms is ignored: the Enter that opened the dialog from a field of the page must not also
press it. Every action that writes to Jira goes through such a dialog first (nothing changes in Jira
with one click): field suggestions, links, comments, test sets, epics, new tests, bugs, executions,
sign-off, assignees, NCR comments and undo.

### Stored data and project reset (`store.rs`)
`Store::project_counts` / `reset_project` list and delete, in one transaction, what is kept per project: reports,
history, cached AI answers (`analysis_cache`), unpublished drafts, field suggestions, story snapshots, test reviews,
NCR marks and the saved check results (`verify:` / `testsets:` settings keys). History, NCR marks and test reviews can
be kept. Published drafts stay so publishing never creates a test twice. The route refuses (409) while a job of the
project runs, clears the lead-view cache and can start a fresh analysis. `clear_embeddings` empties the vector table
for all projects; vectors are recomputed on the next run.

### Backup and restore (`backup.rs`, `Store::copy_all`)

A backup is an SQLite file with this app's tables. `back_up` makes a new file with `Store::open` (so it has the current
schema), attaches it and copies every table except `embeddings` in one transaction. Settings are copied in Rust:
`SECRET_KEYS` are taken out of `ui_settings` / `ui_settings_unused`, and `OWN_KEYS` (the access password and its
sessions) stay out. `backup_info` holds the app's name, version and time; a file without it is not a backup, so the
app's own database, which holds tokens, is refused too.

`POST /api/backup/check` streams the body to a temporary file next to the database and opens it read-only with
`trusted_schema=OFF`: header, `quick_check`, no views, triggers or virtual tables, `backup_info`, version not newer. It
answers an id and the counts of both sides. `POST /api/backup/restore {id}` (409 while a job or a Jira write runs) keeps
a copy (`<database>-before-restore-<time>.db`, the newest three), then replaces all tables in one transaction using the
columns both files have, so backups of earlier versions work. **Tokens only stay for the same server**: a file could
name another address, and a kept token would then be sent there (`App::tokens_for_others`).

### House style

`style_guide` and up to 3 `style_example_tests` (fetched with `key in (…)`) are appended to the gap
instructions. Empty adds nothing, so cached results stay valid.

### Output language

`language_rule(output_language)` is appended to the brief, gap and review instructions. It leaves keys
and fixed enum values (type, priority, field) in English. English adds nothing, so existing cached
results stay valid.

## 4. AI gateway integration

The gateway client only needs a base URL, an auth header and a model name, all from `.env`:

| Setting | Example | Meaning |
|---|---|---|
| `AI_API_STYLE` | `openai` / `anthropic` | Request format the gateway speaks |
| `AI_BASE_URL` | `https://ai-gateway.mycompany.com/v1` | Gateway URL |
| `AI_API_KEY` | `***` | Key/token issued by the gateway team |
| `AI_AUTH_HEADER` / `AI_AUTH_PREFIX` | `Authorization` / `Bearer ` | Some gateways use `api-key`, `x-api-key`, `Ocp-Apim-Subscription-Key` |
| `AI_EXTRA_HEADERS` | `{"x-team":"qa"}` | Cost-center or tenant headers the gateway requires |
| `AI_MODEL` | `claude-opus-5-5` | Model name as the gateway exposes it |

- **`openai` style** – also covers **local model servers** (Ollama, LM Studio, vLLM, llama.cpp, LocalAI) and OpenRouter; no auth header is sent when `AI_API_KEY` is empty, `json_schema` structured output is used where supported (falling back to `json_object`, then prompt-only), and `<think>` blocks from reasoning models are stripped.
  Gateway use: `POST {base}/chat/completions` with JSON-mode. Works with LiteLLM, Azure APIM, Portkey, Kong AI Gateway and most in-house gateways.
- **`anthropic` style** – `POST {base}/v1/messages` (Anthropic Messages API, `anthropic-version: 2026-10-21`), Claude Opus 5.5 by default, with server-side refusal fallbacks (`AI_ANTHROPIC_FALLBACKS=false` turns them off if the gateway strips beta headers). There is no official Anthropic Rust SDK, so this adapter uses plain HTTP.
- Every response is requested as JSON and checked against the Rust types (JSON schema generated with `schemars` and included in the prompt); see *Any model* for what happens with other answers.
- **Data protection**: everything sent to the AI and to the embedding model is masked first (§ Privacy). Never credentials. Prompt sizes are capped and batched.

### Any model (`gateway.rs`, `answer.rs`, `loose_json.rs`)

- **Requests** (`Gateway`): each model has a `Way`: address (chat or responses, with or without `/v1`), JSON format (schema, object,
  none), role of the instructions, name and size of the answer limit, stream, and the fields left out. A refusal is read
  (`after_refusal`): what it names is changed (`Known`), an unclear one tries a simpler request (`Try`), and what has nothing to
  do with the request (key, unknown model, filter) is an error at once (`No`). A way that worked is kept; one that worked before
  is not changed by an unrelated refusal. The answer is taken from wherever the server puts it (content, parts, tool call,
  Responses, Ollama, Gemini, event stream).
- **Reading** (`answer::read`): finds the JSON in the text (without the thoughts before it), reads it with `loose_json` if it is
  not strict, and fits it to the schema of the Rust type (`Fitter`): names by similarity and synonyms (also Turkish), entries as
  a list, by key, alone or one per line, fixed words by meaning, numbers in texts, lists as text. The result says whether it is
  complete, lacks entries, or ends in the middle of the only one (`End`). `BugAnswer` and `Script` have their own readers.
- **Asking again** (`ask`): 3 rounds: as asked; with the problem and an outline of the form; without an enforced format. A cut-off
  answer is asked for shorter; a text that is too long for the model is shortened (one entry) or split (several).
- **Many entries** (`Entries`): `each` returns what was found per entry and asks again only for missing ones, in halves when a
  request is too long or a filter refuses it, so one bad entry costs only itself. `together` is for questions about a whole
  (epics, categories, questions). What a model can take (`Learned`) is used for the rest of the job.
- **Refusals** (`ai_trouble.rs`): a filter (446, 451, or a 400/403 that says so) is `Declined`, which costs only the text it is about.
  A 403 without a reason counts as one while the model has answered other requests, up to 8 in a row; then it is an error.
  `UsedUp` (quota or budget) is never retried, `Busy` is waited out in `Metered`. A wait longer than *Keep retrying* is tried
  twice more and then given up with the time the server named.
- **Lost connections**: closed before the answer came, the request is repeated; the second time (or at once when it was quiet for
  20 s) the answer is read as a stream, which keeps proxies from closing it. The way is kept like any other.
- **Lengths**: `estimate_tokens` weighs characters (Turkish and other letters outside ASCII count more). Real counts from
  answers and refusals correct it per model (`counted`, `at_most`), and `TooBig.fits` says which share of a text can stay.
- **Cancelling**: a job runs in `progress::job`; `or_cancelled` drops the request the job waits for, which closes the connection.
  In the page, `api(path, {ai: text})` shows the waiting line with *Stop* (`aiWait`); stopping or closing the dialog ends the
  request, and the server drops the handler with everything it waits for. Tests: `tests/ai_server.rs`.
- **Failures**: `NoAnswers` when nothing was answered and earlier results exist: the job fails and they stay
  (`tests/ai_outage.rs`). Otherwise the job counts what is missing and gives the reason. `from_ai` keeps an error of the AI
  apart from one of Jira with the same status.
- **Diagnostics**: `Meter.answers` counts answers read at once, asked again and unreadable, and keeps the last 20 problems in
  memory only (they hold project texts). The connection test asks for a sample of 3 entries.
- **Measured** by `tests/ai_models.rs`: 14 features with 38 kinds of models (other names, by key, prose, cut off, refused
  parameters, …) must give what a model without faults gives.

### Link rules (`linkrules.rs`, `server/links.rs`)

`link_rules` in the settings: `LinkRule {from[], to[], link, direction, phrase, case, note, expected, only_by, only[], strict}`; `direction` is seen
from `from` (`outward`, `inward`, `both` when the link type has the same words on both sides), `phrase` keeps Jira's words for the page.
`JiraApi::link_kinds` reads the types with both phrases; `link_types` is derived from it.

- **Reading**: `jira_cache::Cached::with_rules` passes every issue read through `linkrules::sort`. For a pair of types with a `strict` rule, links
  that no rule describes move from `Issue.links` to `Issue.other_links`: coverage, traceability and verification need no rules of their own.
- **Creating**: `connect` finds the first rule for the two types whose case is wanted (`publisher.rs`, `stories.rs`, link suggestions: *covers*, *verifies*;
  `bugs.rs`: *found*) and makes the link in its direction; otherwise the caller's link type is used. A bug or NCR is linked to the execution only by
  a rule. `draft_bug` returns `links_by_type`, so the dialog and the approval show the links of the selected type.
- **Checking**: `check` returns how many issues each rule asks for and has, and the findings: `missing` (required, no link to these types) or `different`
  (linked with these types, but by no rule). `named` are the keys in the issue's text whose type fits. `change_links` adds the new link first
  and then removes the old one. Only a link of the same type in the other direction must go first (Jira removes links by type); it is put back
  when the new one is refused. Every step is in the Jira log. `types` is checked before writing.
- **Suggesting**: `suggest` counts the links between types in the newest issues. Which side leads is fixed by role (tests lead stories; bugs and NCRs
  lead tests, executions and stories), so a rule reads the same whichever side the link was made from.
- **Diagram**: `linkDiagram` places types in columns by role and draws neighbours through the gap, types of one column beside it, and longer
  ways over the top; labels keep their distance.

### Privacy (`privacy.rs`)

Features do not mask texts themselves. `build_backends` wraps the metered gateway in `Private` and the embedder in
`PrivateEmbedder`, so the system prompt (with the project knowledge), the user prompt and the texts for similarity search
all pass the same `Masks`. A `Session` per request numbers what it hides (`[EMAIL_1]`, `[CUSTOMER_1]`), and puts it back into
the answer, also as `CUSTOMER_1` or `[customer 1]`; "customer 1" without brackets are the model's own words.
`[CUSTOMER_1]` always stands for the spelling in the user's list, another spelling in the text gets `[CUSTOMER_1b]`.
A text that already has such a name keeps it, and the number is not used.

- **Secrets** (`privacy/find.rs`) are found by the name in front of, behind or above them (`"password": …`, `db_password=`,
  `şifresi:`, a table's column) or by their form (keys of known services, `Bearer …`, private keys). A name without a sign
  after it counts only when letters and digits are mixed. They come back as `[SECRET_1]`; code for test automation and
  texts for similarity search have `[HIDDEN]` instead.
- **JSON in a text** (drafts in feedback) is found and each of its texts is masked on its own (`each_text`), so a value ends
  where its quotes end and the draft stays readable.
- **Writes to Jira**: `audit.rs` checks the texts of every write with `check_whole`; a placeholder that is left stops it.

- **Addresses and clause numbers**: four numbers with dots are an IP address when the text says so (server, host, ping, a port,
  a scheme, a mask), when they are in a private range, or when a part is larger than clause numbers get; not after
  "section", "table", "version" or at the start of a heading.
- **Long numbers**: only what can be checked: cards (start and Luhn), IBAN (mod 97), Turkish ID (check digits), phone numbers.
- **List of requests** (`ai_sent`): purpose (from the title of the answer's schema), project and document (`privacy::about`,
  a task-local set by the request guard, the job runner and features that read documents), server, model, size, how much
  was masked. The texts of the last 50, and what the server answered to them, are in memory only.

### Long texts (`fit.rs`)

`fit::text` cuts at one place's limits: 30,000 characters of a story, 15,000 of its criteria, 6,000 of a test and 40,000 of all tests of
a story together (`fit::share`: short ones leave their room to long ones). `fit::batches` puts fewer entries into a request when they
are long. A text that was cut, here or because the server found it too long (`ai::shortened`), is noted in a task-local (`fit::watch`):
the request guard turns it into the header `x-ai-cut`, which the page shows as a card, and `run_background` into the job's note.
Texts that speak to an AI are noted in the same way (`x-ai-addressed`).
The analysis keeps `StoryGap::cut` with the saved result, so the report's warning stays when the result is used again.

### Steps of many tests (`jira_steps.rs`)

`JiraApi::steps_of` reads the steps Xray keeps outside the description: with a search for the field "Manual Test Steps", else with Xray's
export (`/api/test?keys=`), else test by test (at most 1,000). The first tests decide which way works. Xray Cloud: `getTests`.
`Issue::test_text` is the description with these steps; analysis, field review, missing stories and similarity search use it.

### Images (`pictures.rs`)

`Ai::complete_with` takes pictures; the gateway sends them as `image_url`, `input_image` or an Anthropic `image` block, to
`AI_PICTURE_MODEL` or the main model. With `AI_PICTURES=auto`, `readable` asks once per server and model for the colours of three
stripes in random order: a model that ignores the picture cannot name them. The result is kept; an unreachable server leaves it open.

### Setup assistant (`setup.rs`, `#setup` in the page)

Shown by `init()` when Jira or the AI is not configured, unless prefs `setup` is `skipped`; also from
Settings. It keeps a settings patch in the page and only uses endpoints that take unsaved settings:
`test-jira` (now also returns `projects`), `models`, `test-ai`, and `POST /api/settings/discover?project=KEY`,
which reads `issue_types`, `JiraApi::link_types` (`/rest/api/2/issueLinkType`) and `JiraApi::fields`
(`/rest/api/2/field`) and runs `setup::suggest` (name rules: test type, story types plus Bug, NCR types,
Xray types, *Tests* link, acceptance criteria / severity fields; only custom fields are returned).
The last step saves the patch with `PUT /api/settings`, pins the chosen projects and sets prefs
`setup: "done"`.

**Selection boxes in Settings.** `POST /api/settings/jira-lists?projects=A,B` takes the unsaved form too and returns what this Jira has
(`setup::lists`): the issue types of the pinned projects and of the whole Jira (`JiraApi::all_issue_types`,
`/rest/api/2/issuetype`), link types, fields (custom ones first) and the values of the severity field from the create form of an NCR or
bug. A list that cannot be read is named in `problems`; without any the answer is `ok: false` with the reason, and the page shows text
fields. In the page a field with `pick` is drawn by `jiraPick`; it always keeps a saved value, also one that Jira does not have.

### Prompt cache (`ai.rs`)

`cache_key(model, system)` = `jta-` + hash: requests with the same instructions share it. OpenAI
format: `prompt_cache_key` in the body (dropped for the rest of the run after a 400/422 naming it);
Anthropic format: the system prompt as a text block with `cache_control: ephemeral`. Optional
`ai_session_header` carries the key as a header for sticky routing. Prompts keep the shared part
first: system (instructions, house style, team knowledge, schema), then the brief, then the
stories. `usage.prompt_tokens_details.cached_tokens` / `cache_read_input_tokens` go to
`Totals.cached_input_tokens`.

## 5. Safety & governance

- Settings (including tokens) can be edited in the web UI. Tokens are write-only from the browser's point of view, stored in the owner-only SQLite file, and `ADMIN_TOKEN` can protect changes when the app is reachable by others.

- **Access password** (`access.rs`): when the address is not a loopback one, or `ACCESS_PASSWORD` is set, `guard` answers
  everything except `/api/sign-in` and the logo with 401 (`x-sign-in: 1`; the sign-in page for pages) unless the request
  has a session cookie or `Authorization: Bearer <password>`. The cookie is `HttpOnly`, `SameSite=Lax`, and `Secure` behind
  HTTPS (`X-Forwarded-Proto`); only a digest of the session is kept, tied to the password, so a new password ends all
  sessions. A wrong password waits a second, and at most four are checked at a time.
- On a loopback address the server rejects requests whose `Host` is not local (DNS rebinding) and state-changing requests from another `Origin` (CSRF), so websites open in the user's browser cannot drive the app.
- In the desktop app, tokens live in the OS credential manager (Windows Credential Manager, macOS Keychain, Secret Service), not in the database.
- Updates are only installed when their signature matches the public key compiled into the app.

- **Human in the loop**: every change in Jira is confirmed by the user. `AUTO_PUBLISH=true` only skips the review of new drafts.
- `DRY_RUN=true` makes publishing log the payload instead of calling Jira.
- `MAX_PUBLISH_PER_RUN` caps how many issues can be created in one go (one click on *Add N approved to Jira*).
- One Jira write per project at a time (`Store::begin_write`), and the same choice creates an execution, a test set or a bug only once a minute (`Store::not_just_made`), so nothing is created twice by a double click.
- Every created issue is labeled `ai-generated` and the description says it was AI-drafted, so the issues are easy to find, review or bulk-delete.
- Least-privilege Jira account: read on the projects, plus *Create issues* and *Link issues* only.
- Audit trail: each draft keeps who approved it and when, and the Jira key it produced.

## 6. REST API

| Method & path | Purpose |
|---|---|
| `GET /api/projects` | List Jira projects (with pinned flag and last analysis time) |
| `GET /api/news`, `POST /api/news/done` | What changed in the pinned projects and the next step for each issue; marking as done |
| `GET/PUT /api/prefs`, `GET /api/overview`, `GET /api/projects/{key}/history` | Pinned projects, their overview, coverage history |
| `POST /api/projects/{key}/analyze` | Run the full pipeline; returns the report and creates drafts |
| `GET /api/projects/{key}/report?format=md` | Latest report as JSON or Markdown |
| `GET /api/projects/{key}/drafts` | List drafts |
| `PUT /api/drafts/{id}` | Edit a draft (title, steps, …) |
| `POST /api/drafts/{id}/approve` / `reject` / `reopen` | Review |
| `POST /api/projects/{key}/publish` | Create approved drafts in Jira |
| `POST …/drafts/fields`, `GET/PUT …/new-tests/defaults`, `GET …/new-tests/suggestions` | Assignee, test set, labels and components of new tests; project defaults; suggestions |
| `GET/POST /api/projects/{key}/testsets`, `POST …/testsets/{set}/tests`, `POST …/testsets/suggest` | Test sets and grouping suggestions |
| `GET/POST /api/projects/{key}/reset`, `GET/DELETE /api/storage/embeddings` | Stored data: reset a project, clear embeddings |
| `GET/PUT …/knowledge`, `POST …/knowledge/proposals/{field}/{accept\|dismiss}`, `POST …/knowledge/questions/ask`, `POST …/knowledge/questions/{id}/answer` `{answer, comment}`, `POST …/knowledge/questions/{id}/dismiss`, `PUT/DELETE …/knowledge/answers/{id}`, `GET …/knowledge/export`, `POST …/knowledge/import` `{data, mode}`, `POST …/knowledge/lessons/learn`, `POST …/knowledge/lessons/{id}/{accept\|dismiss}` | Project knowledge and the AI's questions |
| `GET/POST …/specs` (raw file body, `?name=&replaces=&as=new\|ask`), `POST …/specs/{doc}/check?only=open`, `GET …/specs/stories`, `PUT/POST …/specs/{doc}/requirements` (status or ignore / edit, split, merge, add), `PUT …/specs/{doc}/requirements/{id}`, `POST …/specs/{doc}/gap`, `GET …/specs.xlsx`, `DELETE …/specs/{doc}` | Specifications: upload, check against stories, ignore, draft, Excel |
| `GET …/specs/{doc}/plan`, `GET …/plan/estimate?steps=`, `POST …/plan/stories` `{ids}`, `POST …/plan/run` `{steps, only?}`, `POST …/plan/review` `{ids, status}`, `PUT/DELETE …/plan/items/{id}`, `POST …/plan/clear`, `POST …/plan/create` `{fix_version?, all?}` | From a specification to Jira: the drafts, run steps, approve or reject, edit, start over, create in Jira |
| `GET/POST /api/standards`, `GET/DELETE /api/standards/{id}`, `…/chapter`, `…/items/{n}`, `…/page/{n}`, `…/search`, `…/sending`, `…/compare/{other}`; per project `…/standards/{id}/scope`, `/design`, `/answer`, `/matrix`, `/matrix.xlsx`, `/cases.json`, `/link`, `/takeover` | Standards: library, scope, test design, conformance |
| `GET/POST …/link-rules/check`, `GET …/link-rules/suggest` | Link rules: issues that do not follow them, change links, suggestions |
| `GET …/stories`, `POST …/stories/find`, `POST …/stories/{id}/draft` / `publish` / `dismiss` / `reopen`, `PUT …/stories/{id}` | Missing stories: find, draft, edit, create in Jira |
| `POST /api/projects/{key}/drafts/bulk`, `POST /api/projects/{key}/regression/execution`, `POST /api/projects/{key}/executions` `{tests, into?, summary, version, plan, assignee, due}`, `GET /api/waiting?project=`, `GET /api/jira-log` | Bulk edit of drafts, test execution for a release, tests into a new or open execution, what waits in runs and releases, changes made in Jira |
| `POST …/repository/folders`, `POST …/repository/suggest`, `GET …/repository/find`, `POST …/repository/change`, `POST …/repository/merge`, `POST …/repository/ai`, `POST …/repository/tests/{test}/ai`, `GET/PUT …/repository/tests/{test}` | Test repository: folders, search in steps, one test |
| `GET …/suite`, `POST …/automation/{test}`, `GET …/drafts/export?format=feature` | Test suite health, automation candidates and scripts, Cucumber feature file |
| `GET/POST …/signoff` (`?format=md\|docx\|pdf`), `PUT …/signoff/standards` `{version, standard, out}`, `GET …/signoff/{id}`, `POST …/signoff/{id}/comment`, `GET …/executions/{exec}/burndown` | Release sign-off report, one page for managers, a standard left out of a release, sign-off and its documents, execution burndown |
| `GET …/knowledge/export`, `POST …/knowledge/import` `{data, mode: preview\|merge\|replace}` | Project knowledge shared with the team as a file |
| `GET /api/update`, `POST /api/update/check`, `POST /api/update/install` | In-app updates (desktop app only) |
| `POST /api/privacy/preview`, `GET/DELETE /api/privacy/sent`, `GET /api/privacy/sent/{id}`, `GET /api/ai/pictures`, `GET /api/ai/wait`, `GET /api/ai/usage?days=`, `GET/POST /api/projects/{key}/ai-compare` | What would be sent, what was sent, whether the model reads images |

## 7. Roadmap

- **Xray / Zephyr Scale native steps** – a publisher adapter that writes steps into the test-management fields (Xray GraphQL, Zephyr Scale REST) instead of the description.
- **Linked Confluence pages** – read the pages linked from a story for a richer project brief.
- **Messages to a team** – a Slack/Teams message when an automatic analysis finds new gaps.
- **Jira Forge app** – the same backend behind an "Analyze tests" panel inside Jira.
- **SSO** for the web UI (OIDC via the company IdP) and per-user Jira OAuth instead of a service account.
- **Feedback loop** – rejected drafts and their reasons feed back into the prompt to improve suggestions.
