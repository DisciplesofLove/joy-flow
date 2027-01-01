# Joy Flow

A workflow engine in one Rust program: triggers, steps, a visual editor, schedules, webhooks,
saved sign-ins, a run history, AI steps, MCP in both directions, signed packages and
WebAssembly plug-ins. It is the workflow engine of Joy OS, where it runs as an ordinary
user-space program (`/bin/joyflow`), and it runs the same way on Linux.

Our own design and code. n8n, Windmill and z8run were looked at as products only; no code was
taken from any of them. Licence: Apache-2.0 (see `LICENSE`).

## Build and run

    cargo build --release                 # a normal build
    cargo build --release --target x86_64-unknown-linux-musl   # the static one Joy OS carries (9.7 MB)

    joyflow serve                 the engine + editor at http://127.0.0.1:5670/
    joyflow run FILE|NAME|ID      run a workflow now and print its result (--steps, --data JSON)
    joyflow list | runs | show RUN | import FILE | export NAME | on NAME | off NAME
    joyflow steps                 the kinds of step
    joyflow signin set NAME KIND field=value...
    joyflow build 'WORDS'         a workflow from plain words
    joyflow templates [ID]        ready-made workflows; with an id, saves one
    joyflow app list | add ADDRESS-OR-FILE [NAME] | mcp CONNECTION [NAME] | remove NAME   apps, and adding your own
    joyflow pack NAME [FILE]      a workflow as a signed package
    joyflow trust | plugin | share   signers this computer knows, plug-in steps, other computers
    joyflow shelf [add | remove | take | make]   free signed workflows on the web
    joyflow receipt RUN | check FILE [DATA] | id NAME | name NAME.joy | whose NAME.joy   signed run receipts
    joyflow mcp                   Joy Flow as an MCP tool server (stdio)
    joyflow import --joycreate [DIR]   bring in every flow JoyCreate has saved
    joyflow secret [set NAME VALUE | copy NAME | remove NAME]   secrets for {{ $secret.NAME }}

Settings from the environment: `JOYFLOW_PORT` (default 5670), `JOYFLOW_HOME` (default
`~/.joy/flows`), `JOYFLOW_RUNS` (runs at once, default one per processor),
`JOYFLOW_BROWSER` (the Chromium to drive), `JOYFLOW_UTC_OFFSET`, `JOYFLOW_ALLOW_HOST`
(extra names the editor answers to, see the API rules), `JOYFLOW_BIND` (the address to
listen on, default `127.0.0.1`). A host can set limits (none by default):
`JOYFLOW_MAX_WORKFLOWS` (most saved), `JOYFLOW_MAX_ACTIVE` (most switched on) and
`JOYFLOW_TRIGGERS_OFF` (start steps, comma-separated, a switched-on workflow may not use).
`JOYFLOW_CATCH_UP=1` makes every schedule that was due while Joy Flow was off run once
at start, as if each had "run once when it is back" ticked (for a host that is switched
off between jobs and started for them).

Built programs for Linux (static musl), Windows and macOS are attached to each tagged
release (`v0.4.1` and on) with a `SHA256SUMS.txt`; `.github/workflows/release.yml` builds
them when a `v*` tag is pushed.

## The flow format

A workflow is one JSON object. This one answers a web call with a greeting:

```json
{
  "name": "Hello hook",
  "active": false,
  "nodes": [
    { "id": "in",  "type": "trigger.webhook", "name": "Call",
      "params": { "path": "hello", "method": "any", "respond": "when finished" },
      "pos": [80, 120] },
    { "id": "set", "type": "data.set", "name": "Greet",
      "params": { "fields": [ { "name": "greeting", "value": "Hello {{ $json.name }}" } ], "keep": true },
      "pos": [360, 120] }
  ],
  "edges": [
    { "from": "in", "out": "main", "to": "set", "in": "main" }
  ]
}
```

Top level:

| Field | Meaning |
|---|---|
| `name` | The workflow's name. |
| `nodes` | The steps (below). |
| `edges` | The connections (below). |
| `active` | `true` = switched on: its schedules, webhooks, forms and watchers are live. New and imported workflows start `false`. |
| `about` | A sentence about it (optional). |
| `tests` | Its saved tests (optional): see "tests for workflows" below. |
| `settings` | Optional. `settings.after_stop: "leave"` keeps a run that was going when Joy Flow stopped from carrying on at the next start. `settings.allow` is "what this workflow may touch": `{on, folders, programs, hosts, ai, joycreate}`. Switched on, every step is held to the list. `settings.on_error` names a workflow (name or id) to run when a run fails; it gets `{flow, flow_id, error, step, run_id, started_by}`. |
| `id`, `created`, `updated` | Given by Joy Flow when it is saved. |

A node:

| Field | Meaning |
|---|---|
| `id` | A short name of your own, unique in the workflow. Edges and `$node["id"]` use it. |
| `type` | The kind of step, for example `http.request`. `joyflow steps` or `GET /api/node-types` lists all 73 with their settings. |
| `name` | The label on the canvas. |
| `params` | The step's settings. Any text setting may hold `{{ }}` expressions. A setting left out takes its default. |
| `pos` | `[x, y]` on the canvas. |
| `on_error` | `"stop"` (default: the run fails), `"continue"` (an item `{error, input}` goes on out of `main`) or `"branch"` (it goes out of the `error` output). |
| `retry` | `{ "times": N, "wait_ms": MS }`, optional (up to 10 tries). |
| `disabled` | `true` = skipped; items pass through. |
| `pinned` | A list of items that stands in for the step's result in runs by hand (optional). |

An edge is `{ "from": NODE, "out": OUTPUT, "to": NODE, "in": INPUT }`. Most steps have one
output, `main`. If has `true` and `false`; Switch has `case1` to `case4`, then `case5` and up for each line of its `more` setting, and `else`; Filter has `main` and
`rejected`; Wait for approval has `approved` and `declined` (with `timeout_minutes` and `on_timeout`: decline, approve or fail); Loop has `loop` and `done`; a
step with `on_error: "branch"` also has `error`. Inputs are `main`, and Merge has `a` and `b`. An edge may go backwards
(that is how Loop works).

Data moves as items: a list of JSON objects. A step gets the items of the step before it and
gives items on. An output with no items starts nothing.

Kinds of step, by `type` prefix: `trigger.*` (manual, schedule, form, webhook, rss, files,
watch, email, app, start, error, flow), `data.*` (with `data.date`, and `data.dedupe` whose
`remember` keeps what it has seen from run to run), `logic.*`, `code.js`, `flow.*`,
`http.request`, `html.extract` (parts of a page by CSS selector:
`{field, selectors: {title: "h1", links: {css: "a", attr: "href", all: true}}, text_only}`),
`joy.tool` (a JoyCreate tool by name with JSON `args`),
`file.*`, `sys.*`, `ai.*` (ask, classify, extract, agent, atom), `mcp.call`, `app.call`,
`email.*`, `db.postgres`, `s3.object`, `git.run`, `browser.page`, `web.read`, `rss.read`,
`plugin.run`, `remote.run`, `craft.tool`, `note`.

### Expressions

Inside `{{ }}`: `$json` (the current item), `$index`, `$items`, `$node["id"]` or `$("id")`
(another step's result), `$vars` (saved variables), `$env`, `$now`, `$run`, `$workflow`,
`$trigger`, `$nowLocal`, `$timestamp`, `$secret.NAME`; `+ - * / %`, comparisons,
`&& || ?? ?:`; text and list methods (`.upper()`, `.split(",")`, `.length` and so on).

Also: `.strip_html()`, `.truncate(N)`, `.slug()`, `.urlencode()`, `.matches("regex")`,
`.match("regex")`, `.matchAll("regex")`, `.replacePattern("regex", "with")`,
`.parse_json()`, `.asNumber()`, `.ifEmpty("x")`, `.compact()`; dates:
`.date("%Y-%m-%d %H:%M")` (strftime codes), `.addMinutes(N)`, `.addHours(N)`,
`.addDays(N)`, `.addWeeks(N)`, `.toMs()`. If and Filter have a `matches` test.

`$secret.NAME` is a saved secret: one of Joy Flow's own (`joyflow secret set NAME VALUE`),
or else one from JoyCreate's Vault, asked for through JoyCreate's tool door (tool
`vault_secret`, args `{name, via}`), so JoyCreate decides and logs each read. A secret's
value is blanked out of the run history. With an allow-list on, the workflow needs
`joycreate: true` to use `$secret` from the Vault or `joy.tool`.

### Other files Joy Flow reads on import

`POST /api/workflows` and `joyflow import` also take a signed package (made by
`joyflow pack`; a changed package is refused and the signer is shown) and a file exported
from n8n (about 150 node types are translated; what has no match becomes a pass-through step
with a note saying what it was), and a flow saved by JoyCreate
(`{name, steps, links}`): all its kinds of step are translated, its `{{ json.x | trim }}`
expressions are rewritten to Joy Flow's, and it arrives switched off with
`from: {app: "JoyCreate", id, was_on}`. `joyflow import --joycreate` brings in the whole
folder once, with what each flow's Remove duplicates and feed steps had already seen.

## What 0.6.0 added

- **Chat memory**: "Ask the local AI" keeps each talk under a name (`memory`, e.g. `{{ $json.chat_id }}`), so a chat bot remembers what was said before.
- **Search documents** (`ai.docs`): finds the passages of your files that best answer a question, by words (BM25) and, with an embedding model such as Ollama's `nomic-embed-text`, by meaning. `@offline-docs` searches JoyCreate's Offline Docs. It can have the AI answer from what it found. The index lives in `doc-index/` and only changed files are read again.
- **AI agent** can search documents and use JoyCreate's tools by name, besides MCP servers, workflows, web pages and a folder.
- **Model picker**: model boxes list the models the AI address offers.
- **One-click sign-in** for Google, Microsoft, Slack, GitHub and X; Telnyx by API key.
- **54 ready-made apps** (34 new: Gmail, Google Drive and Docs, Outlook, OneDrive, Teams, X, LinkedIn, Facebook Pages, Telnyx, Mailchimp, SendGrid, Mailgun, Brevo, HubSpot, Pipedrive, Salesforce, Zendesk, Intercom, Jira, Asana, ClickUp, Linear, monday.com, GitLab, Shopify, WooCommerce, WordPress, Dropbox, Zoom, Typeform, Supabase, Bitly, Calendly). The list is `src/apps.json`.
- **Editor**: Shift+click or Shift+drag selects several steps; Ctrl+A takes all; copy, paste, move and delete work on the whole group.
- `JOYFLOW_JOYCREATE_DATA` names the folder holding JoyCreate's tool and A.T.O.M doors (the Electron JoyCreate sets it).

## What 0.7.0 added: any app

- **An app from an API description.** Most services publish a description of their API (OpenAPI 3 or Swagger 2, JSON or YAML). Give Joy Flow its address, or paste it, and the service becomes an app like the ready-made ones: one action per operation, with its details, and the lists marked so they can start a workflow. In the editor: Apps, Add an app. On the command line: `joyflow app add ADDRESS-OR-FILE [NAME]`. Up to 400 actions per app; the app is a file under `apps/` in Joy Flow's home.
- **An app from a tool server (MCP).** A saved tool server connection becomes an app with one action per tool, its settings as the details: `joyflow app mcp CONNECTION [NAME]`, or the Apps window.
- **When an app has something new** (`trigger.app`): a start step that looks at one of an app's lists every few minutes (new issues, rows, orders, messages, answers...) and starts once for each entry it has not seen before. The first look only notes what is there. `id` names the field that tells entries apart. It is held to the workflow's "what it may touch" list like any step.
- **185 ready-made apps** (131 new), among them Mattermost, Google Chat, Webex, Pinterest, Instagram, YouTube, Postmark, Resend, Kit, ActiveCampaign, Klaviyo, MailerLite, Freshdesk, Front, Confluence, Bitbucket, Smartsheet, Coda, Sentry, PagerDuty, Datadog, Vercel, Netlify, Cloudflare, Baserow, NocoDB, Directus, Google Tasks, Contacts, Forms and Analytics, Microsoft To Do, Calendar, Excel and SharePoint, Square, Paddle, QuickBooks Online, Xero, Cal.com, Eventbrite, Jotform, Toggl Track, Clockify, Perplexity, Tavily, Brave Search, Firecrawl, DeepL and Hacker News. They are written from the services' public API pages and have not all been tried with a real account.
- **n8n import knows about 100 more steps**: n8n's app steps (Gmail, Google Sheets, Notion, Airtable, HubSpot, Jira and the rest) come across as "Use an app" with their details, and n8n's app triggers as "When an app has something new". The remark on each says what to check.
- An action may now carry `query` (details that go in the address when filled in), `types` (details sent as a number, yes/no, list or object), `drop_empty` (details left empty are not sent), `about` and, for a list, `id`.

## What 0.7.1 added: app actions are standard steps

- **Every app action is a step in the step list.** Type an app's name ("slack", "notion") or what you want done ("send email") in "Find a step..." and pick the action. It lands on the canvas with its app, action and details filled in. App starts are there too ("When GitHub has something new").
- No other workflow program is needed or used. A workflow file saved from n8n still opens: it is turned into a Joy Flow workflow made of these standard steps.

## What 0.8.0 added: starts from JoyCreate

- **When something happens in JoyCreate** (`trigger.joycreate`): a start step for when Joy Flow runs beside JoyCreate. JoyCreate says what happened (`POST /api/events`) and every switched-on workflow that waits for that event starts with its details. The events: `mail:new`, `crm:lead`, `desk:ticket`, `calendar:soon`, `calendar:ended`, `sale:made`, `form:sent`, `file:shared`, `file:new`, `web:changed`, `reminder:due`. "Only if it mentions" narrows a start to entries that have that text. One workflow is started this way at most 60 times an hour.

## What 0.9.0 adds

Everything from here to "The API on port 5670" is new in 0.9.0.

### Runs that carry on after a stop

- **A run is no longer lost when Joy Flow stops in the middle of it** (a crash, a power cut, a restart, an update). Under `joyflow serve` a run's place is written down as it goes (`going/RUN.json`: what the steps so far gave and what is next). At the next start, every run that was going carries on from the step it was on, under the same run id; its record gets `carried_on: N`. The steps before that one are not done again. The step that was going is done again, since nobody can know how far it got.
- The place is written before every step that changes something outside the run, and at most every quarter second through steps that only shape data, so the cost is small.
- A run that was going three times when Joy Flow stopped is not started a fourth time.
- `settings.after_stop: "leave"` (Settings: untick "carry the run on when it is back") keeps the old way for a workflow where doing a step twice would do harm: the run is marked `interrupted` and stays so.
- A web call that was waiting for the run's answer when Joy Flow stopped gets no answer; the run still finishes.

### Limits for each workflow

- **Most runs at once** (`settings.at_once: N`): no more than N runs of the workflow work at the same time; the rest show as `queued` and go when one ends. Good for a workflow that talks to a service that allows one call at a time.
- **Most starts a minute** (`settings.per_minute: N`): once the workflow has been started N times in the last minute by web calls, forms, schedules or events, the next start is turned away. A web call gets `429` with a plain message. Runs started by hand or through `POST /api/workflows/ID/run` are not counted.
- **The same call twice starts one run.** A web call to `/webhook/PATH` that carries an `Idempotency-Key` header (or `X-Idempotency-Key`) is remembered for a day in `calls/WORKFLOW.json`. The same key again starts nothing and is answered `200 {"run": ID, "status": "duplicate"}` with the first run's id. Payment and shop services send such a key when they try a call again.

### The run board

- **All runs, searchable.** "All runs" in the editor has a box to find runs by anything: the workflow's name, an error, or data a step worked on (a customer's name, an order number), and a list to show only the failed, the ones going now, and so on. `GET /api/runs` takes `status` (`failed` means error or interrupted) and `search`; the newest 5000 runs are looked through.
- **How each workflow is doing.** Above the list: runs, failures and the share that failed, the usual and the slowest time and the last error of every workflow over the last day, 7 or 30 days, worst first. `GET /api/stats?days=7` gives the same, and so does the MCP tool `run_stats`.
- **A note each morning when something failed.** Once a day, from eight by this computer's clock, one notification names the workflows that failed in the last day. Nothing is sent when all went well. `JOYFLOW_DAILY_NOTE=off` switches it off.

### Tables

- **Tables of Joy Flow's own.** A workflow can keep rows between runs (customers, orders it has seen, a to-do list) with nothing to set up. One table is one plain file, `tables/NAME.json`; every row gets an `id` that is never used twice, and `created` and `updated`.
- **The Table step** (`data.table`): `add a row`, `find rows`, `change rows`, `add or change` (change the row if it is there, else add it), `remove rows`, `count rows`. Rows are picked by one column's value (`field`, `equals`), or `id`. The columns to set are written like Set fields, or the whole item becomes the row. Items that find or change nothing go out of the `none` output, so "not there yet" and "there" can take different paths. A table is made the first time a row is added.
- **Tables in the editor**: see the tables, make one, add and remove rows, change a cell by clicking it, add a column, save as CSV.
- `joyflow table [list | show NAME | csv NAME | remove NAME]`.
- A table holds up to 100,000 rows; past that, use the PostgreSQL step.

### Tests for workflows

- **A workflow carries its own tests**, under `tests`. Each has a `name`, the `data` to start with (and `trigger`, the start step, if there are several), optional `pins`, and what to `expect`:

  ```json
  { "name": "A customer is greeted",
    "data": {"name": "Ada"},
    "pins": { "send": [{"sent": true}] },
    "expect": { "status": "success", "result": [{"greeting": "Hello Ada"}],
                "contains": "Ada", "steps": ["greet"], "not_steps": ["refuse"] } }
  ```

- `pins` stand in for steps that reach outside (a mail sent, a payment taken): the step is not run and gives the items written here, so a test can run as often as wanted. A step is named by its id or its label.
- `expect.status` is `success` (the default) or `error`. `expect.result` need only name what matters: other fields, and items after the ones listed, may be anything. `contains` looks for words in the result, or in the error. `steps` must have run; `not_steps` must not.
- **In the editor**: Tests (top bar) lists them, runs one or all, shows in plain words why one failed, and makes a test from the last run ("the same start, the answer it gave").
- **Before switching on**: with "Run the tests before this workflow is switched on" ticked (`settings.test_before_on`), a workflow with a failing test stays off and says which test and why. This holds in the editor, `joyflow on` and the MCP tool.
- `joyflow test NAME [TEST]` runs them and ends with exit code 1 if one fails; `POST /api/workflows/ID/tests` (`{"workflow": {...}?, "only": "name"?}`) and the MCP tool `test_workflow` answer `{tests, passed, failed, results: [{name, ok, why, run, ms}]}`. `POST /api/runs/RUN/as-test` gives a test made from a run.
- A test run is kept in the history as started by `test`; it starts no failure workflow and is left out of the run board's counts.

### A chat page for a workflow

The "When a chat message arrives" start (`trigger.chat`) gives a workflow its own chat page at `http://127.0.0.1:5670/chat/` plus the path you choose. No other program is needed.

- Each message starts a run with `message`, `session` (one talk in one browser) and `history` (the talk so far as `[{role, content}]`, ready for an AI step). The run is in the history as started by `chat`.
- What the workflow ends with is shown as the answer: the field you name, else the last item's `reply`, `answer`, `text`, `message` or `output`.
- The talk is remembered per session for as many turns as you set (10 by default), in `chats/` under Joy Flow's folder, and is shown again when the page is reloaded. "New chat" starts a fresh one. A run that ends with `remember: false` answers but keeps its turn out of the talk.
- When a run fails, the person chatting is told only that something went wrong; the reason is in the run. `/chat-test/PATH` works while the workflow is off, runs the draft and shows the reason.
- A program can talk to it too: `POST /chat/PATH` with `{"message": "...", "session": "..."}` answers `{"ok", "reply", "session", "run"}`.
- The template "A chat that checks before it answers" puts Guardrails between the chat and the local AI.

### 126 templates to start from

"Start from a template" (and `joyflow templates`) offers 126 ready-made workflows in 14 groups: Everyday, Files, Web, AI, Email, Sales, Support, Marketing, Money, Developer, Team, Home, Data and Safety. A box at the top finds them by what they do or the app they use ("slack", "invoice", "approval").

- Each one arrives switched off, as an ordinary workflow to change to your needs.
- The tests hold every template to the real step list: each setting is one its step has, each app action is one that app has with that action's values, it saves like a hand-made workflow, and it runs from start to end with every outside step stood in for.
- Templates that use an app (Slack, Stripe, Shopify, HubSpot and so on) were not run against those services. The field names they read from an app's answer follow that app's own API and may need a touch after your first real run.
- Most of them are written in `tools/make_templates.py`, which writes `src/templates_more.json`. To add one, add it there and run the script.

### Instant app starts

"When an app has something new" looks at the app every few minutes. For a start the moment something happens, let the app call you: on "When a web address is called", set **Calls are signed by** to GitHub, Stripe, Shopify, Slack, GitLab, Telegram, or "other" (an HMAC-SHA256 of the body in a header you name).

- Every call must then carry that app's own signature, checked over the bytes exactly as they arrived (`src/signed.rs`). A wrong or missing signature gets 403 and starts nothing. Stripe and Slack sign the time too; a call more than five minutes old is refused.
- A delivery the app sends twice (GitHub's delivery id, Stripe's event id, Shopify's webhook id, Slack's event id) starts one run.
- Slack's "is this address yours?" question is answered by itself, after its signature is checked.
- The step's settings show the address to paste into the app, with a Copy button and where in the app it goes.
- The app has to reach the address. Joy Flow answers on this computer only, so an app on the internet needs a public address that leads here: a tunnel, or a cloud workspace's own address (`JOYFLOW_ALLOW_HOST`).
- The signature checks are tested against signatures worked out separately with Python. No real GitHub, Stripe, Shopify, Slack, GitLab or Telegram account has called it yet.

### A Python step

"Code (Python)" runs your Python on the items, beside the JavaScript step. It uses the Python installed on this computer (python3, python or py; or one you name, such as a virtual environment's), so `import pandas` works if you have pandas.

- The code is the body of a function: `items` is the list of dicts, and you `return` a list. Per item, use `item` and return a dict, or change `item` and return nothing. `vars`, `trigger` and `index` are there; `print()` goes to the step's log.
- A mistake comes back with its line in your code and, per item, which item it was. A time limit ends code that hangs.
- It is not a closed box the way the JavaScript step is: Python can reach files, the network and programs. A workflow with permissions on must allow the program `python3`, and the builder's own test run stands in for it rather than running it.
- Joy Flow does not carry Python inside it. Without Python 3 on the computer the step fails and says so.
- Tested on Linux with Python 3.13. Not run on Windows or macOS yet.
- A workflow file from n8n with Python code now arrives as this step, with a note about n8n's own names.

### Content IDs and receipts

- **Content ID.** Every workflow has a fingerprint of exactly what it does: its steps, their settings and how they are joined (`joyflow receipt id NAME`, `GET /api/workflows/ID/content-id`). The same workflow has the same ID on every computer; change one setting and it changes. Where steps sit on the canvas, notes, tests, pinned data and whether it is switched on do not count.
- **Receipts.** Tick "Keep a signed receipt of each run" in a workflow's Settings and each run ends with a short note signed by this computer's key (the one `joyflow pack` signs with): the workflow's content ID, fingerprints of what went in and what came out, how it ended, how many steps, when. None of the data itself is in it. The run bar's Receipt button shows and saves it; `joyflow receipt RUN [FILE]` and `GET /api/runs/ID/receipt` give it too.
- **Checking one.** `joyflow receipt check FILE [DATA]` (or `POST /api/receipts/check`) works on any computer: it says whether the receipt is unchanged and who signed it (a signer you know by `joyflow trust`, or not), and with DATA, whether that is the data the run gave.
- **.joy names.** `joyflow receipt name terry.joy` puts a .joy name on this computer's receipts and prints the text record (`joy.flowKey` = this computer's signing key) for the name's owner to save on the name. A check then asks the .joy resolver on Arbitrum One for that record: if it holds the key that signed, the receipt is from that name; if it holds another key or nothing, the check says the name is not theirs; if the chain can't be reached, it says the name was not checked. Joy Flow only reads (`src/names.rs`): it holds no wallet and never writes to the chain. `joyflow receipt whose NAME.joy` shows a name's record. `JOYFLOW_NAMES_RPC` names another RPC address, or `off`. No real name carries the record yet, so the yes answer was tested against a stand-in chain only; the real chain was read once and answered that genesis.joy has no record.
- A receipt proves that this key signed this note and that nothing changed since. It does not prove the computer was honest about what it ran.

### Runs across computers

"Run on another computer" sends work to one named computer. "Run on whichever computer is free" (`remote.pool`) uses several as one:

- Name the computers (connections of kind "Another computer running Joy Flow") and the workflow each of them holds. Every computer is asked how busy it is; the work goes to the one doing least.
- A computer that is off or can't be reached is passed over. Work on its way to a computer that drops out goes to the next one. A computer that answers "no" (wrong password, no such workflow, the run failed) ends the step with that reason, since another computer would say the same.
- "Shared out among the computers" deals the items among all that answer, has them work at the same time, and gives the results back in the first order.
- The step's log says which computer did what.
- If a computer does the work and the answer is lost on the way back, the work is sent to another, so it can be done twice. Use it for work that is safe to repeat.
- Tested with one process playing the computers (two that answer, one that is off). Not yet tried between two real PCs.

### Shelves: workflows people share

A shelf is a folder on any web server: one `shelf.json` and the signed workflow packages it lists. It is the free half of a marketplace; nothing on a shelf is paid for.

- **Make one:** `joyflow shelf make FOLDER "NAME" WORKFLOW...` writes a signed package per workflow and the `shelf.json`. Put the folder on a web server and give people the address of `shelf.json`.
- **Take from one:** "Start from a template", then "Workflows other people share": paste a shelf's address, see what is on it and who signed each, click one. Or `joyflow shelf add ADDRESS`, `joyflow shelf`, `joyflow shelf take ADDRESS PACKAGE`.
- **What is checked:** the package's signature, that it is the very workflow the shelf listed (its content ID), and that the signer is the one the shelf named. It arrives switched off with its allow-list on, and says whether you know the signer.
- Shelf addresses are https (or this computer). A package sits beside its shelf or at a whole https address.
- Paid workflows and a listing in Joy Marketplace are not part of this; see below.

### Paid workflows

Give "When a web address is called" a **price per call, in USDC**, and that workflow is for sale. Joy Flow holds no wallet and checks no payment. JoyCreate's pay-per-call (x402) does both.

- A call to a priced address is answered `402` with the price and starts nothing, unless it carries this computer's pay key in the `X-Joy-Paid` header. The key is a random secret in Joy Flow's folder (`paid.key`) that JoyCreate, on the same computer, reads.
- JoyCreate's gateway is the address buyers call. It asks for the USDC, checks the payment, passes the call on with the pay key and the payer (`X-Joy-Payer`), and collects only when Joy Flow answers that the run ended well. A failed run costs the buyer nothing.
- A paid call is always answered when the run has ended, even if the step says "at once". The run sees `$json.paid` (`usd`, `payer`); the pay key never reaches the run's data.
- `GET /api/paid` lists what is for sale: path, price, workflow and its content ID.
- The gateway passes on only `Content-Type`, `Accept` and `Idempotency-Key` from the buyer. A call answered `duplicate` (the same Idempotency-Key again) is not charged. A buyer who pays only from credit has no payer address, so `$json.paid.payer` is empty then.
- The JoyCreate side (the gateway's `/v1/flows/PATH`) is in joycreate-rust PR 523. It was tried against a real `joyflow serve` with a stand-in payment check. Nothing here has moved money, on a test network or a real one.

### Selling workflows on Joy Marketplace

JoyCreate lists Joy Flow workflows in your store on Joy Marketplace, priced in USDC, with either of the marketplace's two licenses:

- **Download:** the buyer gets the workflow. JoyCreate packs it with `GET /api/workflows/ID/package` (signed here) and the item's file is that package. When the buyer opens it, JoyCreate hands it to their Joy Flow (`POST /api/workflows?import`), which checks the signature and keeps it switched off with its allow-list on, like any package.
- **Use only:** the workflow stays on this computer. Tick **Only for Joy Marketplace license holders** (`licensed: true`) on its "When a web address is called" step. That address then starts nothing without the pay key, priced or not. JoyCreate's use-only host checks on the chain that the caller's wallet holds the license (or a running rent pass, or pays for that one use with x402), then calls the address with the pay key, the wallet in `X-Joy-Payer` and how it got in (`license`, `rent pass`, `paid use`) in `X-Joy-License`. The run sees them as `$json.paid.payer` and `$json.paid.license`.
- `GET /api/paid` lists licensed addresses too, with `licensed: true` and the workflow's id. The gateway sells only the priced ones per call.

### A builder that tests its own work

"Describe a workflow" (and `joyflow build`, `POST /api/build`, MCP `build_workflow`) does not hand over a workflow it has not tried.

- The AI is asked for the steps and for one to three tests of them: a start item, what should run, what should not, words the result should hold.
- Joy Flow runs those tests itself. Every step that reaches outside (a web request, a file, an email, the AI, a notification, an app) is stood in for by a sample item, so nothing is sent, written or spent while it is tried.
- A failing test goes back to the AI with the reason, and it answers again (up to four tries in all, counting answers that were not a valid workflow).
- What you get says how it went ("It passed its 2 tests"), and the tests stay on the workflow under Tests, ready for "Run the tests before this workflow is switched on". If tests still fail after the last try you get the workflow anyway, with a note saying so.

### What the AI used, what it cost, how good it was

Every AI step is counted, with nothing to set up.

- **On each step and each run**: calls, tokens in and out, and the cost (`ai` in the run's record: `calls`, `tokens_in`, `tokens_out`, `tokens`, `cost`). The editor shows it when a run ends, and All runs adds it up per workflow and in total. A workflow called by another counts for the run that called it.
- **Cost** is the service's own figure when it reports one, 0 for a model on this computer, and else comes from your price list (All runs, "AI prices"; `GET`/`PUT /api/ai-prices`: a model's name or part of it, with dollars per million tokens in and out). A call with no price known is shown as "not priced". Joy Flow ships no price list of its own, so nothing is guessed.
- **An allowance**: "Most AI tokens in one run" (`settings.ai_tokens_per_run`). Once a run has used it, its next AI call is refused and the run fails, so a loop can't run up a bill.
- **Scores**: the "Score an answer" step (`ai.score`) has the AI mark a text from 1 to 5 against what you ask of it, in plain words. The mark and its reason go on the item, marks under the pass mark go out of `low`, and All runs shows each workflow's average, so you can see whether a change made the answers better or worse.

### Guardrails

The Guardrails step (`ai.guard`) checks text before it goes to an AI, a customer or another app. Its built-in checks run on this computer and need no model:

- **Private data**: email addresses, phone numbers, card numbers (checked digit by digit, so an order number is not taken for one), bank account (IBAN) and social security numbers.
- **Passwords, keys and tokens**: private keys, wallet keys, AI provider, GitHub, AWS, Slack, Google and Stripe keys, sign-in tokens, and `password: ...` written out.
- **Instructions slipped in for an AI**: "ignore your instructions", a new role, a request for the hidden instructions, jailbreak wording, a made-up system message.
- **Words you ban**, and a longest length.
- **Your own rule** in plain words ("No promises about delivery dates"), judged by the local AI. The text reaches the model as data to check. If the model can't be asked, the step fails: nothing passes unchecked.

When something is found the item goes out of `blocked` (the default), or the part found is replaced by its kind (`[email address]`) and the item carries on, or the run stops. Each item gets a `guard` report: `ok`, what kind of thing was found and a masked hint, never the thing itself.

### Draft and live

Changing a workflow that is switched on changes what runs, at once. A workflow that keeps a live copy does not: you work on a draft, and what runs changes only when you publish.

- Tick "Keep a live copy: changes run only after Publish" in the workflow's settings (`settings.keep_live`). The copy saved at that moment becomes the live one (`live` in its file: steps, connections, settings, and when it was published).
- From then on Save changes only the draft. Schedules, web calls, forms, events, other workflows (`flow.run`, agents), failure workflows, `POST /api/workflows/ID/run`, `joyflow run` and the MCP tool `run_workflow` all use the live copy.
- Run and Tests in the editor, and `joyflow test`, use the draft. So do `joyflow run NAME --draft` and `{"draft": true}` on the run call.
- **Publish** (top bar, `joyflow publish NAME`, `POST /api/workflows/ID/publish`, MCP `publish_workflow`) makes the saved draft the live copy. With "Run the tests before this workflow is switched on" ticked, a failing test stops the publish and the old copy keeps running.
- The settings window offers "Throw away the changes since the last publish" (`POST /api/workflows/ID/unpublish`), which puts the draft back to the live copy. Every published copy that a later save replaces is also in History.
- Unticking the box makes the draft what runs again, at once.

### Web requests that fetch every page

Most services hand out a long list a page at a time. The Web request step can fetch all of it and
give back one list. Under "When the answer comes in pages" pick how the service pages:

- follow the next link (the answer's `Link` header, or a place in the body you name, such as `next`)
- count pages: 1, 2, 3...
- skip what was read (offset)
- use the cursor the answer gives (name the place, such as `paging.next_cursor`)

"Where the list is in the answer" names the list (`data`, `results.items`); leave it empty when the
body is the list. The answer then has `body` (every row), `pages` (how many were fetched) and `more`
(true when "stop after this many" cut it short). A next link is only followed on the computer the
first page came from. When a service answers 429 (slow down), the step waits as long as the service
asks, at most a minute, and tries again up to three times; `waited_for_service` says how often.

### Pick data by clicking

A step's Settings now end with "Data you can use": the fields the steps before it gave in the last
run (or their pinned test data), each with what it held. Click a box, then click a field, and the
right expression is put in at the cursor: `{{ $json.customer.email }}` for the step just before,
`{{ $("Step name").json.total }}` for an earlier one. Nothing to remember or type.

### Approve from a link, and runs that wait for a call

**Approve from a phone.** "Wait for approval" can also send its question to a web address: the
incoming webhook of a Slack, Teams or Discord channel, or a service of your own. The message
carries a link to a small page with the question and two buttons, Approve and Decline, and room
for a note. Anyone who has the link can answer; the link holds a key nobody can guess. Opening the
page changes nothing (chat apps open links by themselves to show a preview); only a button answers,
and only once. The question still shows under Approvals in Joy Flow as well.

**Wait for a call.** Every run has its own address, `{{ $run.resume_url }}`. Give it out in an
earlier step (in an email, to a payment service, to another workflow), then add a Wait step set to
"this run's own address is called". The run is set aside, survives restarts, and carries on when
the address is called; what the call carried arrives as `call` (`body`, `query`, `method`). "How
long" becomes the longest it waits (0 = as long as it takes); after that the run goes on with
`call.called` false.

Both links start with this computer's own address, which only works on this computer. Put the
address other people reach your Joy Flow at (a tunnel, a cloud workspace) in the variable
`public_address` (or `JOYFLOW_PUBLIC_URL`) and the links use it.

### Chat answers that appear as they are written

On "Ask the local AI", switch on "In a chat, show the answer while it is being written". The
workflow's chat page then shows the words as the model writes them instead of "Thinking..." until
the end. A thinking model's reasoning stays hidden. When the run ends, what the workflow finally
answers takes the place of the words shown, and tokens are counted as usual. Leave it off when a
later step checks the answer (Guardrails, an approval): words already shown cannot be taken back.
Your own page can do the same: POST `{"message": "...", "stream": true}` to the chat address and
read the events (`{"piece": "..."}` while it writes, then one with `"done": true` and `reply`).

### Backup, restore and a health check

- `joyflow backup [FILE] [--with-runs]` writes everything Joy Flow keeps (workflows, tables,
  connections, keys, plug-ins, chats, waiting runs) into one file. Run history is left out unless
  you add `--with-runs`. The file holds your saved connections and keys, so keep it to yourself.
- `joyflow restore FILE` puts a backup into the data folder. A file that is already there is never
  replaced, so restoring twice or into a folder in use loses nothing; to go back to a backup
  exactly, restore into an empty folder (`JOYFLOW_HOME`).
- `joyflow doctor` (and a click on the "Engine ready" line in the editor, or `GET /api/doctor`)
  says in plain words what works and what does not: the data folder, damaged workflow files,
  whether the engine is running and is this version, waiting runs, failures in the last day, the
  local AI, Python, and the address other people can reach.

### Forms with pages and files

In a form's questions, a line of dashes (`---`, or `--- Page title`) starts a new page. The form
then shows one page at a time with Back and Next, and checks a page's must-fill questions before
going on. A question of kind `(file)` lets the person add a file: it is kept in Joy Flow's own
`uploads` folder and the run gets `name`, `path`, `bytes` and `type`, ready for Read a file, an
email attachment or an AI step. The whole form may carry at most 32 MB.

### See what changed, keep workflows in Git, send run records out

- **What changed.** History lists a workflow's earlier versions; "What changed" beside one shows,
  in words, what differs from the canvas now: steps added, removed and renamed, each setting that
  changed (before and after), connections made and cut, workflow settings.
- **Workflows in a Git folder.** Set the variable `git_folder` to a folder of yours. Every save
  writes the workflow there as one readable file (`name--id.json`); a rename moves it, a delete
  removes it. When the folder is a Git folder, each change is also committed ("Joy Flow: saved
  'Name'"). Joy Flow only adds and commits its own files, never yours, and never pushes.
- **Run records to your own monitoring.** Set the variable `runs_to` to a web address and every
  finished run's record is POSTed there as JSON: workflow, status, times, error, AI use, and each
  step's name, kind, time and item counts. The data the steps worked on is not sent.
  `runs_to_only: "failed"` sends failures only; `runs_to_header: "Name: value"` adds a header for a
  listener that wants a key.

## People and roles

Joy Flow is yours alone until you add someone. When others should reach it, through a cloud address, a tunnel or the network, give each person a key and a role of their own:

```
joyflow people add Terry owner      # the first person must be an owner
joyflow people add Dana runner [EMAIL]   # prints Dana's key, once
joyflow people                      # who is added
joyflow people remove Dana          # the key stops working at once
joyflow people log                  # who changed what
```

The editor has the same under **People** (owners only). Adding a name again gives that person a new key and takes the old one away.

| Role | May |
|---|---|
| owner | everything, including people, connections, variables, sharing, plug-ins |
| editor | make, change, delete and run workflows, tables, tests |
| runner | see workflows and runs, run saved workflows, stop runs, answer approvals |
| viewer | see workflows and runs; not variables, not waiting approvals |

Once at least one person is added, every call to `/api/` that does not come from this computer itself must carry a key, as the header `X-Joy-Key: jf_...` or `Authorization: Bearer jf_...`; the editor asks for it and keeps it in the browser. A call made on this computer to `127.0.0.1` stays the owner's without a key, so the command line, `joyflow mcp` and JoyCreate work as before. A call that arrives through `JOYFLOW_ALLOW_HOST` or carries `X-Forwarded-For` counts as coming from outside. Webhook, form, chat and answer addresses are not part of this: they keep their own keys and signatures.

Only a fingerprint (SHA-256) of each key is kept, in `people.json`. Every call that changes something is written to `audit.jsonl` with who made it, when and how it went (`GET /api/audit`, owners only; one older file is kept past 4 MB). `GET /api/me` says who a key belongs to.

What this is not: an editor's workflow can do on this computer whatever its steps are permitted to do, so make someone an editor only if you would let them use the computer.

### A workflow for some people only

In a workflow's **Settings**, an owner can tick "Only the people picked here may use this workflow" and give each person a part in it: see it, see and run it, or change it. In the file that is `settings.access`, for example `{"Dana": "runner", "Eve": "editor"}`.

- Someone who is not picked does not see the workflow or its runs at all; its address answers "no such workflow".
- Nobody gets more than their own role: a viewer picked as editor still only looks.
- Owners always have everything, and only an owner can change the list. An editor's save keeps it as it was.
- An empty list keeps the workflow for owners alone.

This covers the workflow, its runs, tests, history and waiting approvals. Tables, connections and templates are shared by everyone whose role reaches them, and the totals on the runs board count every workflow.

### Company sign-in

Instead of handing out keys, an owner can let people sign in with the account their company already gives them. Anything that speaks OpenID Connect works: Google, Microsoft Entra, Okta, Auth0, Keycloak and others. In **People**, under "Company sign-in", enter the service's address (its issuer, for example `https://accounts.google.com`), the client ID and secret it made for Joy Flow, and register the return address shown there (`PUBLIC ADDRESS/signin/back`) with the service.

- A person on the list with an email (`joyflow people add Dana runner dana@acme.com`) signs in as that person.
- Optionally, everyone at one email domain is let in with a role you choose (editor at most; owners are always made by name).
- The sign-in page then shows "Sign in with your company account" beside the key box. A sign-in lasts twelve hours, and ends at once when the person is removed.

How it is checked: Joy Flow uses the code flow with PKCE, and takes the identity straight from the service's token address over TLS, which OpenID Connect accepts in place of checking the token's signature. The service's addresses must therefore be `https`. The issuer, audience, expiry, nonce and a confirmed email are all checked. The client secret is kept in `signin.json` (owner-only file) and never shown back. Not built: group-to-role mapping, SAML, and signing people out from the service's side (SCIM).

## Runs as OpenTelemetry traces

`GET /api/runs/ID/trace` gives a run as an OpenTelemetry trace in the JSON a collector accepts at `/v1/traces`: one span for the run and one under it for each step, with times, tries, errors and AI use, and none of the data that went through. To send every finished run that way, set the variable `runs_to` to your collector's address (for example `http://127.0.0.1:4318/v1/traces`) and `runs_to_form` to `opentelemetry`; `runs_to_only` and `runs_to_header` work as for plain run records.

## The API on port 5670

`joyflow serve` listens on `127.0.0.1:5670` only. Everything is JSON. The rules:

- The `Host` must be this computer; calls from pages of other origins are refused.
  `JOYFLOW_ALLOW_HOST=5670--alice.joycreate.app` (a comma list) adds names it also answers
  to, for a front door in the cloud. The header rule below stays.
- Every call that changes something (POST, PUT, DELETE under `/api/`) needs the header
  `X-Joy-Flow: 1`. A web page from elsewhere can't send it.
- Errors come back as `{"error": "..."}` with 400, 403 or 404.

```
curl http://127.0.0.1:5670/api/status
curl -H 'X-Joy-Flow: 1' -d @hello.json http://127.0.0.1:5670/api/workflows
curl -H 'X-Joy-Flow: 1' -d '{"data":{"name":"Terry"}}' 'http://127.0.0.1:5670/api/workflows/ID/run?wait=1'
```

| Call | What it does |
|---|---|
| `GET /` | The editor. |
| `GET /api/status` | Name, version, home folder, runs going, approvals waiting. |
| `GET /api/node-types` | Every kind of step with its settings, defaults and outputs. |
| `POST /api/events` | From JoyCreate: `{"event": "crm:lead", "summary": "...", "data": {...}}` starts the switched-on workflows that begin with "When something happens in JoyCreate" for that event. Answers `{"started": n, "runs": [ids]}`. |
| `GET /api/workflows` | The saved workflows (id, name, active, steps, triggers). |
| `POST /api/workflows` | Save a new one (plain, signed package or n8n export). Gets its own id, starts switched off. `?import` holds it to what its steps need. |
| `GET /api/workflows/ID` | One workflow. |
| `PUT /api/workflows/ID` | Save changes (the version before is kept in its history). |
| `DELETE /api/workflows/ID` | Delete it. |
| `POST /api/workflows/ID/active` | `{"active": true}` switches it on or off. |
| `POST /api/workflows/ID/run` | Run it. Body: `{"data": item or [items], "trigger": node id, "workflow": {...}}`, all optional. Answers 202 `{"run": id}`; with `?wait=1` it waits and answers the whole run record. |
| `POST /api/workflows/ID/publish` | For a workflow that keeps a live copy: the saved draft becomes the copy that runs. |
| `POST /api/workflows/ID/unpublish` | Throw the draft's changes away: back to the live copy. |
| `POST /api/workflows/ID/tests` | Run its tests (all, or `{"only": "name"}`); `{"workflow": {...}}` tests what is on screen. |
| `POST /api/workflows/ID/step` | Run one step alone: `{"node": id, "items": [...]}`. |
| `GET /api/workflows/ID/history`, `.../history/V`, `POST .../history/V/restore` | The last 50 saved versions; bring one back. |
| `GET /api/workflows/ID/package` | The workflow as a signed package. |
| `GET /api/runs?workflow=ID&limit=N&status=S&search=WORDS` | The run history, newest first; `status` and `search` narrow it. |
| `GET /api/tables`, `POST /api/tables` | The tables; make one with `{"name", "columns": [...]}` (an existing one gains the columns it lacks). |
| `GET /api/tables/NAME?limit=N&field=COLUMN&equals=VALUE`, `DELETE /api/tables/NAME` | A table with its newest rows (all, or those where a column has a value); delete it. |
| `POST /api/tables/NAME/rows`, `PUT /api/tables/NAME/rows/ID`, `DELETE /api/tables/NAME/rows/ID` | Add a row (`{column: value}`), change one, remove one. |
| `GET /api/stats?days=N` | How each workflow has done: runs, failures, times, last error. |
| `GET /api/runs/RUN` | One run: status, times, and each step's items. |
| `POST /api/runs/RUN/stop`, `/again`, `/explain` | Stop it, run again from the failed step, have the AI explain the failure. |
| `DELETE /api/runs/RUN` | Remove it from the history. |
| `GET /api/approvals`, `POST /api/approvals/ID` | Questions from "Wait for approval"; answer with `{"approve": true, "note": "..."}`. |
| `GET /api/credentials`, `POST /api/credentials`, `POST /api/credentials/NAME/test`, `DELETE /api/credentials/NAME` | Saved sign-ins (connections). Secrets are sealed on disk and never sent back. |
| `GET /api/ai-prices`, `PUT /api/ai-prices` | Your price list for AI models (dollars per million tokens in and out). |
| `GET /api/doctor` | The health check: what works and what does not, in plain words. |
| `GET /api/variables`, `PUT /api/variables` | The `$vars` object. |
| `POST /api/build` | `{"text": "plain words", "current": workflow?, "ai": connection?}` gives a workflow for the canvas (not saved). |
| `GET /api/templates`, `POST /api/templates/ID/use` | Ready-made workflows. |
| `POST /api/needs` | What a workflow's steps would touch (folders, programs, hosts, AI). |
| `GET /api/trust`, `POST /api/trust` | This computer's signing name and key, and the signers it knows. |
| `GET /api/plugins`, `POST /api/plugins`, `DELETE /api/plugins/NAME` | WebAssembly plug-in steps. |
| `GET /api/share`, `PUT /api/share` | Sharing with other computers. |
| `POST /api/mcp/tools`, `POST /api/try` | Used by the editor: a tool server's tools; try an expression. |
| `GET /api/apps`, `POST /api/apps`, `DELETE /api/apps/NAME` | The apps (ready-made and your own). `POST` adds one from `{"url"}` or `{"text"}` (an API description) or `{"mcp"}` (a saved tool server connection), with an optional `"name"`. Only your own can be removed. |
| `GET /api/models?credential=NAME&url=ADDRESS` | The models an AI address offers (its `/v1/models`, else Ollama's `/api/tags`), for the model boxes. |
| `GET /api/oauth`, `POST /api/oauth/start`, `GET /api/oauth/status/STATE` | One-click sign-in (OAuth 2 with PKCE) for Google, Microsoft, Slack, GitHub and X: the services, whether their app is saved, and the callback address. `start` takes `{"provider", "client_id", "client_secret", "name", "scope"}` and gives the service's page to open. |

Not under `/api/`, and without the header:

| Address | What it does |
|---|---|
| `ANY /webhook/PATH`, `/hook/PATH` | Starts the switched-on workflow whose "When a web address is called" step has that path. The call's body, query and headers arrive as the item. Answers when the run finishes (or at once, if the step says so) with what "Answer / Return" set. A step may ask for a secret, sent as `X-Joy-Secret`, `X-Joy-Token`, `?secret=`, `?token=` or `Authorization: Bearer`. |
| `GET /oauth/callback` | Where a service sends the browser back after a one-click sign-in. Joy Flow swaps the code for tokens and saves the connection (a refreshing OAuth 2 one, or an API key when the token never runs out). |
| `ANY /webhook-test/PATH` | The same for a workflow that is not switched on, for trying it out. |
| `GET /form/PATH`, `POST /form/PATH` | The web form of "When a form is filled in". |
| `/api/peer/hello`, `/run`, `/step` | Only when sharing is on (`joyflow share on`): another computer's "Run on another computer" step, with `Authorization: Bearer` and the sharing password. With sharing on Joy Flow listens on the network, but outsiders get these three addresses and nothing else. |

`joyflow mcp` offers the same things to an assistant as MCP tools: list_workflows,
run_workflow, build_workflow, save_workflow, list_step_types, switch_workflow, list_runs, run_stats, test_workflow,
get_run.

## How it is built

- `engine.rs`: a queue of (step, input items). Steps with two inputs wait for both.
  Limits: steps per run, seconds per run, depth of workflows calling workflows. Each run on
  its own thread, up to one per processor at once; Web request, Run a program and Ask the
  local AI work on several items side by side.
- `expr.rs`: the `{{ }}` language. `nodes.rs`: the steps. `sched.rs`: schedules (every-N,
  daily, weekly, cron, catch-up), folder and computer watching, mail, and the runs set aside
  for long waits and approvals; one tick a second.
- `store.rs`: plain files under `~/.joy/flows` (workflows/, runs/, history/, parked/, going/,
  credentials.json sealed with ChaCha20-Poly1305, secret.key, variables.json). Writes are
  write-then-rename.
- `http.rs`: the API and `ui.html`, the editor (plain HTML + JS, no build step).
- `creds.rs`: connections: bearer key, user + password, custom header, key in the address,
  `api`, `oauth2`, `ai` (any OpenAI-style chat address), `mcp`, `mcp-web`.
- `build.rs`: workflows from plain words. `agent.rs`: the AI agent step. `code.rs`: the
  JavaScript step (Boa, closed box). `plugin.rs`: plug-ins (wasmi, no imports, metered);
  `plugin-example/` is a whole one. `pack.rs`: signed packages (Ed25519). `peer.rs`: other
  computers. `perms.rs`: what a workflow may touch. `browser.rs`: drives Chromium over
  DevTools. `watch.rs`, `mail.rs`, `pg.rs`, `apps.rs`, `n8n.rs`, `templates.rs`,
  `mcpserver.rs`, `joyflows.rs` (JoyCreate's flows), `clock.rs`.

## Tests

`cargo test` (107 tests). The Browser step runs against a real Chromium when one is found,
and PostgreSQL against a real server when `JOYFLOW_TEST_PG` is set. The S3 signature is
checked against AWS's published example, which is why AWS's documented example key
(`AKIAIOSFODNN7EXAMPLE`) appears in `src/tests.rs`; it is not a real key.
Not tested against the real services: the 20 apps, a real mail provider, a real S3 store.
