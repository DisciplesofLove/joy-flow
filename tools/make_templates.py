#!/usr/bin/env python3
"""Writes src/templates_more.json: the larger part of the template gallery.

Run it after `joyflow serve` has answered GET /api/node-types into a file:
    python3 tools/make_templates.py node-types.json src/templates_more.json
The step list is used to check every app action and the names of its values while
the file is written; `cargo test` checks the result again against the real steps.
"""
import json
import sys

kinds = json.load(open(sys.argv[1]))
kinds = kinds if isinstance(kinds, list) else list(kinds.values())[0]
by_type = {k["type"]: k for k in kinds}
VALUES = {t: [p for p in by_type[t]["params"] if p["name"] == "values"][0]["defaults_by"] for t in ("app.call", "trigger.app")}

out = []


def S(id, type, name, params=None, after=None):
    step = {"id": id, "type": type, "name": name, "params": params or {}}
    if after:
        step["after"] = after
    return step


def app_params(kind, app, op, values):
    known = [v["name"] for v in VALUES[kind][f"{app}/{op}"]]
    for name in values:
        assert name in known, f"{app}/{op} has no value '{name}' (it has {known})"
    return {"app": app, "op": op, "values": [{"name": n, "value": values.get(n, "")} for n in known]}


def call(id, label, app, op, after, **values):
    return S(id, "app.call", label, app_params("app.call", app, op, values), after)


def when_app(label, app, op, every=5, **values):
    p = app_params("trigger.app", app, op, values)
    p["every"] = every
    return S("t", "trigger.app", label, p)


def daily(time, name=None):
    return S("t", "trigger.schedule", name or f"Every day at {time}", {"mode": "daily", "time": time})


def weekly(time, days, name):
    return S("t", "trigger.schedule", name, {"mode": "weekly", "time": time, "days": days})


def every(n, unit, name=None):
    return S("t", "trigger.schedule", name or f"Every {n} {unit}", {"mode": "every", "every": n, "unit": unit})


def form(path, title, fields, thanks="Thank you. Your answers were sent.", name="The form"):
    return S("t", "trigger.form", name, {"path": path, "title": title, "fields": fields, "thanks": thanks})


def hook(path, name="A web call arrives", **more):
    return S("t", "trigger.webhook", name, {"path": path, **more})


def files(folder, name, pattern="", events="added"):
    return S("t", "trigger.files", name, {"folder": folder, "pattern": pattern, "events": events})


def notify(id, name, title, body, after, once=False):
    return S(id, "sys.notify", name, {"title": title, "body": body, "once": once}, after)


def fields(**kv):
    return [{"name": k, "value": v} for k, v in kv.items()]


def T(id, group, about, name, *steps):
    assert all(t["id"] != id for t in out), id
    out.append({"id": id, "group": group, "about": about, "plan": {"name": name, "steps": list(steps)}})


# ---------------------------------------------------------------- Everyday
T("weather-morning", "Everyday", "Each morning, gets the forecast for your place and tells you in one sentence what to expect.", "This morning's weather",
  daily("07:00"),
  call("w", "Get the forecast", "Weather (Open-Meteo)", "Forecast for a place", "t", latitude="40.71", longitude="-74.01"),
  S("a", "ai.ask", "Say it in a sentence", {"prompt": "Say in one short sentence what today's weather will be, from this forecast: {{ $json }}", "into": "answer"}, "w"),
  notify("n", "Tell me", "Today's weather", "{{ $json.answer }}", "a"))
T("birthday-reminders", "Everyday", "Each morning, looks through a table of birthdays and reminds you of the ones that are today.", "Birthday reminders",
  daily("08:00"),
  S("d", "data.date", "Today's month and day", {"value": "", "format": "%m-%d", "into": "today"}, "t"),
  S("f", "data.table", "Find today's birthdays", {"table": "Birthdays", "do": "find rows", "field": "day", "equals": "{{ $json.today }}"}, "d"),
  notify("n", "Remind me", "Birthday today", "It is {{ $json.name }}'s birthday.", "f"))
T("drink-water", "Everyday", "Every two hours, a small reminder to drink some water and stand up.", "A reminder to drink water",
  every(2, "hours"),
  notify("n", "Remind me", "Time for a break", "Drink some water and stand up for a minute.", "t"))
T("evening-journal", "Everyday", "Each evening, adds today's date to your journal file and opens it for you to write.", "Evening journal",
  daily("21:00"),
  S("w", "file.write", "Start today's entry", {"path": "~/Documents/journal.md", "content": "\n## {{ $now }}\n\n", "how": "add to the end"}, "t"),
  notify("n", "Nudge me", "Journal", "Today's entry is ready in Documents/journal.md.", "w"))
T("week-ahead", "Everyday", "On Sunday evening, shows you what is on your Google Calendar for the coming week.", "The week ahead",
  weekly("18:00", "sun", "Sunday at 6 PM"),
  call("c", "Read the calendar", "Google Calendar", "List coming events", "t", calendar_id="primary", **{"from": "{{ $now }}"}, most="25"),
  S("a", "data.aggregate", "Put them in one list", {"into": "events", "field": "summary"}, "c"),
  notify("n", "Show me", "The week ahead", "{{ $json.events.join(' · ') }}", "a"))
T("reading-digest", "Everyday", "On Friday afternoon, emails you the week's new posts from a feed you follow.", "Friday reading list",
  weekly("16:00", "fri", "Friday at 4 PM"),
  S("f", "rss.read", "Read the feed", {"url": "https://example.com/feed.xml", "only_new": True, "most": 15}, "t"),
  S("s", "data.set", "One line each", {"fields": fields(line="{{ $json.title }}: {{ $json.link }}"), "keep": False}, "f"),
  S("a", "data.aggregate", "Put them in one list", {"into": "lines", "field": "line"}, "s"),
  S("m", "email.send", "Email it to me", {"to": "you@example.com", "subject": "This week's reading", "body": "{{ $json.lines.join('\\n') }}"}, "a"))
T("memory-low", "Everyday", "Tells you when the computer is running low on memory, before it slows down.", "Warn me when memory is low",
  S("t", "trigger.watch", "Memory runs low", {"what": "memory runs low", "below_mb": 800}),
  notify("n", "Warn me", "Memory is low", "Less than 800 MB is free. Close something you are not using.", "t"))
T("wifi-back", "Everyday", "Tells you when the Wi-Fi drops and when it is back.", "Tell me when the Wi-Fi changes",
  S("t", "trigger.watch", "Wi-Fi connects or drops", {"what": "Wi-Fi connects or drops", "only": "either"}),
  notify("n", "Tell me", "Wi-Fi", "The Wi-Fi changed: {{ $json.event }} {{ $json.name }}", "t"))
T("quick-task", "Everyday", "A one-box form that puts whatever you type into Todoist as a task for today.", "Add a task from a form",
  form("task", "Add a task", "task: What needs doing? *", "Added."),
  call("a", "Add it to Todoist", "Todoist", "Add a task", "t", task="{{ $json.task }}", due="today"))
T("usb-notes-copy", "Everyday", "When a USB drive is plugged in, copies your notes folder onto it.", "Copy my notes to a USB drive",
  S("t", "trigger.watch", "A USB drive is plugged in", {"what": "a USB drive is plugged in or removed", "only": "plugged in / connected / started"}),
  S("c", "file.manage", "Copy the notes", {"how": "copy", "path": "~/Documents/Notes", "to": "{{ $json.path }}/Notes"}, "t"),
  notify("n", "Tell me", "Notes copied", "Your notes are on the drive.", "c"))

# ---------------------------------------------------------------- Files
T("sort-downloads", "Files", "When a file lands in Downloads, pictures go to Pictures, videos to Videos, and the rest stays.", "Sort my Downloads by kind",
  files("~/Downloads", "A new file in Downloads"),
  S("p", "logic.if", "Is it a picture?", {"left": "{{ $json.name }}", "op": "matches", "right": "\\.(jpg|jpeg|png|gif|webp)$"}, "t"),
  S("mp", "file.manage", "Move it to Pictures", {"how": "move", "path": "{{ $json.path }}", "to": "~/Pictures/{{ $json.name }}"}, "p.true"),
  S("v", "logic.if", "Is it a video?", {"left": "{{ $json.name }}", "op": "matches", "right": "\\.(mp4|mov|mkv|webm)$"}, "p.false"),
  S("mv", "file.manage", "Move it to Videos", {"how": "move", "path": "{{ $json.path }}", "to": "~/Videos/{{ $json.name }}"}, "v.true"))
T("screenshot-tidy", "Files", "Moves new screenshots out of Pictures into their own Screenshots folder.", "Keep screenshots in one folder",
  files("~/Pictures", "A new screenshot", pattern="Screenshot"),
  S("m", "file.manage", "Move it", {"how": "move", "path": "{{ $json.path }}", "to": "~/Pictures/Screenshots/{{ $json.name }}"}, "t"))
T("big-files-report", "Files", "Once a week, lists the files in Downloads that are bigger than 500 MB so you can clear them out.", "Find the big files in Downloads",
  weekly("10:00", "sat", "Saturday at 10"),
  S("l", "file.list", "List Downloads", {"folder": "~/Downloads", "deep": True}, "t"),
  S("f", "data.filter", "Bigger than 500 MB", {"left": "{{ $json.size }}", "op": "is greater than", "right": "500000000"}, "l"),
  S("a", "data.aggregate", "Put them in one list", {"into": "names", "field": "name"}, "f"),
  notify("n", "Show me", "Big files in Downloads", "{{ $json.names.join(', ') }}", "a"))
T("nightly-backup", "Files", "Every night, copies your Documents folder to a Backups folder.", "Back up Documents every night",
  daily("23:00"),
  S("c", "file.manage", "Copy Documents", {"how": "copy", "path": "~/Documents", "to": "~/Backups/Documents"}, "t"),
  S("w", "file.write", "Note when", {"path": "~/Backups/last-backup.txt", "content": "{{ $now }}\n", "how": "replace"}, "c"))
T("share-folder-s3", "Files", "Whatever you drop into a Share folder is uploaded to your storage bucket.", "Upload a folder to storage",
  files("~/Documents/Share", "A new file to share"),
  S("u", "s3.object", "Upload it", {"do": "upload", "key": "{{ $json.name }}", "file": "{{ $json.path }}"}, "t"),
  notify("n", "Tell me", "Uploaded", "{{ $('A new file to share').first().name }} is in the bucket.", "u"))
T("inbox-note-summary", "Files", "When you save a text note into an Inbox folder, the AI on this computer writes a short summary beside it.", "Summarize notes dropped in a folder",
  files("~/Documents/Notes/Inbox", "A new note", pattern=".txt"),
  S("r", "file.read", "Read it", {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "t"),
  S("a", "ai.ask", "Summarize", {"prompt": "Summarize this note in three short bullet points:\n\n{{ $json.text }}", "into": "answer"}, "r"),
  S("w", "file.write", "Save the summary", {"path": "{{ $json.path }}.summary.txt", "content": "{{ $json.answer }}", "how": "replace"}, "a"))
T("csv-into-table", "Files", "Drop a CSV file into an Imports folder and its rows are added to a table.", "Bring a CSV file into a table",
  files("~/Documents/Imports", "A new CSV file", pattern=".csv"),
  S("r", "file.read", "Read it", {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "t"),
  S("c", "data.csv", "Turn it into rows", {"how": "text to items", "field": "text"}, "r"),
  S("a", "data.table", "Add each row", {"table": "Imported", "do": "add a row", "whole": True}, "c"),
  S("s", "data.summary", "Count them", {"field": "id", "how": "count"}, "a"),
  notify("n", "Tell me", "Rows added", "{{ $json.count }} rows were added to the Imported table.", "s"))
T("installer-cleanup", "Files", "Once a month, asks whether to delete the installer files left in Downloads, and deletes them if you say yes.", "Clear old installers",
  S("t", "trigger.schedule", "Monthly", {"mode": "cron", "cron": "0 10 1 * *"}),
  S("l", "file.list", "Find installers", {"folder": "~/Downloads", "pattern": ".exe"}, "t"),
  S("q", "logic.approve", "Ask me first", {"title": "Delete these installers?", "message": "{{ $json.name }}"}, "l"),
  S("d", "file.manage", "Delete it", {"how": "delete", "path": "{{ $json.path }}"}, "q.approved"))
T("notes-history", "Files", "Each time your notes file changes, saves a copy in git, so every version can be brought back.", "Keep every version of my notes",
  S("t", "trigger.watch", "The notes file changes", {"what": "a file's contents change", "path": "~/Documents/Notes/notes.md"}),
  S("g", "git.run", "Save a version", {"folder": "~/Documents/Notes", "do": "save everything (commit)", "message": "Notes changed {{ $now }}"}, "t"))

# ---------------------------------------------------------------- Web
T("webhook-to-table", "Web", "A web address of your own: whatever is sent to it is saved as a row in a table.", "Save web calls in a table",
  hook("collect"),
  S("a", "data.table", "Save it", {"table": "Collected", "do": "add a row", "fields": fields(name="{{ $json.body.name }}", email="{{ $json.body.email }}", note="{{ $json.body.note }}")}, "t"),
  S("r", "flow.respond", "Say it was saved", {"status": 200, "body": {"saved": True}}, "a"))
T("page-change", "Web", "Every hour, reads a web page and tells you when its words have changed.", "Tell me when a page changes",
  every(1, "hours", "Every hour"),
  S("p", "web.read", "Read the page", {"url": "https://example.com/news"}, "t"),
  S("m", "data.memory", "What it said last time", {"how": "read", "key": "page_text", "into": "before"}, "p"),
  S("i", "logic.if", "Changed?", {"left": "{{ $json.text }}", "op": "does not equal", "right": "{{ $json.before }}"}, "m"),
  S("s", "data.memory", "Remember the new words", {"how": "write", "key": "page_text", "value": "{{ $json.text }}"}, "i.true"),
  notify("n", "Tell me", "The page changed", "{{ $json.title }} has new words.", "s"))
T("uptime-many", "Web", "Every ten minutes, checks a list of your websites and warns you about any that fail.", "Watch several websites",
  every(10, "minutes"),
  S("l", "data.items", "My sites", {"items": [{"url": "https://example.com"}, {"url": "https://example.org"}]}, "t"),
  S("g", "http.request", "Call each one", {"method": "GET", "url": "{{ $json.url }}", "fail": False, "timeout": 20}, "l"),
  S("f", "data.filter", "Only the ones in trouble", {"left": "{{ $json.status }}", "op": "is at least", "right": "400"}, "g"),
  notify("n", "Warn me", "A website is in trouble", "It answered {{ $json.status }}.", "f"))
T("rss-to-discord", "Web", "Posts every new entry of a feed into a Discord channel.", "Feed to Discord",
  S("t", "trigger.rss", "A new entry", {"url": "https://example.com/feed.xml", "every": 15}),
  call("d", "Post it", "Discord", "Send a message (webhook)", "t", webhook_url="https://discord.com/api/webhooks/...", text="{{ $json.title }} {{ $json.link }}"))
T("rss-keyword", "Web", "Watches a feed and tells you only about entries that mention a word you care about.", "Alert me on a word in a feed",
  S("t", "trigger.rss", "A new entry", {"url": "https://example.com/feed.xml", "every": 15}),
  S("f", "data.filter", "Mentions my word", {"left": "{{ $json.title }} {{ $json.summary }}", "op": "contains", "right": "rust"}, "t"),
  notify("n", "Tell me", "{{ $json.title }}", "{{ $json.link }}", "f"))
T("short-link", "Web", "A small form: paste a long link and get a short one back as a notification.", "Shorten a link",
  form("shorten", "Shorten a link", "url: The long link *", "Your short link is on its way."),
  call("b", "Shorten it", "Bitly", "Shorten a link", "t", url="{{ $json.url }}"),
  notify("n", "Show me", "Short link", "{{ $json.link }}", "b"))
T("api-to-sheet", "Web", "Each day, reads a number from a web address and adds it with the date to a Google Sheet.", "Log a number to a sheet every day",
  daily("09:00"),
  S("g", "http.request", "Get the number", {"method": "GET", "url": "https://example.com/api/stats"}, "t"),
  call("s", "Add a row", "Google Sheets", "Add a row", "g", spreadsheet_id="", range="Sheet1!A1", row="{{ [$now, $json.body.value] }}"))
T("webhook-relay", "Web", "Takes a web call and passes it on to another address, and tells a Slack channel it happened.", "Pass a web call on",
  hook("relay", respond="at once"),
  call("w", "Send it on", "Webhook (Zapier, Make, n8n, any)", "Send data", "t", webhook_url="https://example.com/hook", data="{{ $json.body }}"),
  call("s", "Tell the channel", "Slack", "Send a message", "w", channel="#general", text="A call to /relay was passed on."))
T("table-api", "Web", "A read-only web address that answers with the rows of one of your tables.", "A small API over a table",
  hook("status", method="GET"),
  S("f", "data.table", "Read the rows", {"table": "Status", "do": "find rows", "limit": 100}, "t"),
  S("a", "data.aggregate", "Put them in one list", {"into": "rows"}, "f"),
  S("r", "flow.respond", "Answer", {"status": 200, "body": "{{ $json }}"}, "a"))
T("quote-request", "Web", "A request-a-quote form: each request is emailed to you straight away.", "Quote request form",
  form("quote", "Ask for a quote", "name: Your name *\nemail: Email (email) *\nwhat: What do you need? (long) *", "Thank you. We will write back soon."),
  S("m", "email.send", "Email it to me", {"to": "you@example.com", "subject": "Quote request from {{ $json.name }}", "body": "{{ $json.what }}\n\nReply to: {{ $json.email }}"}, "t"))
T("headline-log", "Web", "Each day, reads the main headline of a web page and adds it to a file.", "Keep a log of a page's headline",
  daily("12:00"),
  S("g", "http.request", "Get the page", {"method": "GET", "url": "https://example.com", "give": "the whole answer"}, "t"),
  S("x", "html.extract", "Pick the headline", {"field": "body", "selectors": {"headline": "h1"}, "text_only": True}, "g"),
  S("w", "file.write", "Add it to the log", {"path": "~/Documents/headlines.log", "content": "{{ $now }} {{ $json.headline }}\n", "how": "add to the end"}, "x"))
T("youtube-to-discord", "Web", "When a YouTube channel you follow posts a video, puts the link in a Discord channel.", "New videos to Discord",
  when_app("A new video", "YouTube", "List a channel's newest videos", every=30, channel_id=""),
  call("d", "Post it", "Discord", "Send a message (webhook)", "t", webhook_url="https://discord.com/api/webhooks/...", text="New video: {{ $json.title }}"))

# ---------------------------------------------------------------- AI
T("email-triage", "AI", "Reads each new email, sorts it as urgent, normal or newsletter, and tells you only about the urgent ones.", "Sort my email, flag the urgent",
  S("t", "trigger.email", "A new email", {"folder": "INBOX", "every": 5}),
  S("c", "ai.classify", "How urgent is it?", {"text": "{{ $json.subject }}\n{{ $json.text }}", "labels": "urgent, normal, newsletter"}, "t"),
  S("i", "logic.if", "Urgent?", {"left": "{{ $json.category }}", "op": "equals", "right": "urgent"}, "c"),
  notify("n", "Tell me", "Urgent email from {{ $json.from }}", "{{ $json.subject }}", "i.true"))
T("meeting-actions", "AI", "When you save meeting notes into a folder, pulls out the decisions and the actions and saves them beside the notes.", "Actions from meeting notes",
  files("~/Documents/Meetings", "New meeting notes", pattern=".txt"),
  S("r", "file.read", "Read them", {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "t"),
  S("e", "ai.extract", "Find decisions and actions", {"text": "{{ $json.text }}", "fields": "decisions: what was decided, as a list\nactions: who does what by when, as a list", "into": "facts"}, "r"),
  S("w", "file.write", "Save them", {"path": "{{ $json.path }}.actions.txt", "content": "Decisions:\n{{ $json.facts.decisions }}\n\nActions:\n{{ $json.facts.actions }}", "how": "replace"}, "e"))
T("news-summary", "AI", "Each morning, reads a feed and has the AI on this computer tell you the three things worth knowing.", "The news in three lines",
  daily("07:30"),
  S("f", "rss.read", "Read the feed", {"url": "https://example.com/feed.xml", "only_new": False, "most": 20}, "t"),
  S("a", "data.aggregate", "Put the headlines together", {"into": "titles", "field": "title"}, "f"),
  S("s", "ai.ask", "Pick what matters", {"prompt": "From these headlines, tell me the three things most worth knowing, one short line each:\n{{ $json.titles.join('\\n') }}", "into": "answer"}, "a"),
  notify("n", "Show me", "This morning", "{{ $json.answer }}", "s"))
T("help-chat", "AI", "A chat page that answers from your own help documents, and checks each message before the AI sees it.", "A help chat that knows your documents",
  S("t", "trigger.chat", "A message arrives", {"path": "help", "title": "Help", "hello": "Hello. Ask me about our products.", "reply": "reply"}),
  S("g", "ai.guard", "Check it first", {"text": "{{ $json.message }}"}, "t"),
  S("d", "ai.docs", "Answer from the documents", {"query": "{{ $json.message }}", "folders": ["~/Documents/Help"], "answer": True}, "g"),
  S("r", "data.set", "The reply", {"fields": fields(reply="{{ $json.answer }}"), "keep": False}, "d"),
  S("n", "data.set", "Say why not", {"fields": [{"name": "reply", "value": "I can't take that message as it is: it holds {{ $json.guard.why }}."}, {"name": "remember", "value": "{{ false }}"}], "keep": False}, "g.blocked"))
T("translate-folder", "AI", "Drop a text file into a folder and a Spanish translation appears beside it.", "Translate files dropped in a folder",
  files("~/Documents/Translate", "A file to translate", pattern=".txt"),
  S("r", "file.read", "Read it", {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "t"),
  S("a", "ai.ask", "Translate", {"prompt": "Translate this into Spanish. Give only the translation.\n\n{{ $json.text }}", "into": "answer", "max_tokens": 4000}, "r"),
  S("w", "file.write", "Save it", {"path": "{{ $json.path }}.es.txt", "content": "{{ $json.answer }}", "how": "replace"}, "a"))
T("review-sentiment", "AI", "Takes reviews sent to a web address, marks each as positive, neutral or negative, and keeps them in a table.", "Sort reviews by feeling",
  hook("review"),
  S("c", "ai.classify", "How do they feel?", {"text": "{{ $json.body.text }}", "labels": "positive, neutral, negative"}, "t"),
  S("a", "data.table", "Keep it", {"table": "Reviews", "do": "add a row", "fields": fields(text="{{ $json.body.text }}", feeling="{{ $json.category }}", why="{{ $json.reason }}")}, "c"))
T("invoice-facts", "AI", "Reads invoices saved as text into a folder and writes vendor, total and due date into a table.", "Pull the facts out of invoices",
  files("~/Documents/Invoices", "A new invoice", pattern=".txt"),
  S("r", "file.read", "Read it", {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "t"),
  S("e", "ai.extract", "Find the facts", {"text": "{{ $json.text }}", "fields": "vendor: who sent the invoice\ntotal: the amount to pay, as a number\ndue: the date it is due", "into": "facts"}, "r"),
  S("a", "data.table", "Add it to Invoices", {"table": "Invoices", "do": "add a row", "fields": fields(vendor="{{ $json.facts.vendor }}", total="{{ $json.facts.total }}", due="{{ $json.facts.due }}", status="unpaid")}, "e"))
T("answer-and-check", "AI", "Answers a question from a form with the local AI, has the AI mark its own answer, and flags weak answers for a person.", "Answer, then check the answer",
  form("ask", "Ask a question", "question: Your question (long) *", "Thank you. An answer is being written."),
  S("a", "ai.ask", "Answer", {"prompt": "{{ $json.question }}", "into": "answer"}, "t"),
  S("s", "ai.score", "Mark the answer", {"text": "{{ $json.answer }}", "question": "{{ $json.question }}", "least": 4}, "a"),
  S("w", "file.write", "Keep good answers", {"path": "~/Documents/answers.log", "content": "Q: {{ $json.question }}\nA: {{ $json.answer }}\n\n", "how": "add to the end"}, "s"),
  notify("n", "A person should look", "A weak answer", "{{ $json.question }} ({{ $json.score_reason }})", "s.low"))
T("research-brief", "AI", "Give a topic in a form; the AI agent reads the web and saves a short brief as a file.", "Research a topic and save a brief",
  form("research", "What should I look into?", "topic: The topic *", "Working on it. The brief will be in Documents/Research."),
  S("a", "ai.agent", "Research it", {"task": "Research this topic on the web and write a brief of about 300 words with the sources you used: {{ $json.topic }}", "web": True, "max_rounds": 8, "into": "answer"}, "t"),
  S("w", "file.write", "Save the brief", {"path": "~/Documents/Research/{{ $json.topic }}.md", "content": "{{ $json.answer }}", "how": "replace"}, "a"),
  notify("n", "Tell me", "Brief ready", "{{ $json.topic }}", "w"))
T("polite-rewrite", "AI", "A chat page that rewrites whatever you type so it is polite and clear.", "A chat that rewrites politely",
  S("t", "trigger.chat", "A message arrives", {"path": "polite", "title": "Say it politely", "hello": "Type what you want to say and I will make it polite.", "reply": "reply", "turns": 0}),
  S("a", "ai.ask", "Rewrite", {"prompt": "{{ $json.message }}", "system": "Rewrite the user's message so it is polite, clear and short. Give only the rewritten message.", "into": "reply"}, "t"))
T("ask-my-documents", "AI", "A form that answers a question from the documents in a folder, and names the passages it used.", "Ask my documents",
  form("ask-docs", "Ask my documents", "question: Your question *", "Looking it up."),
  S("d", "ai.docs", "Find and answer", {"query": "{{ $json.question }}", "folders": ["~/Documents"], "answer": True}, "t"),
  notify("n", "Show me", "{{ $json.question }}", "{{ $json.answer }}", "d"))
T("commit-message", "AI", "Looks at what changed in a project and has the AI suggest a commit message.", "Suggest a commit message",
  S("t", "trigger.manual", "Run by hand", {}),
  S("g", "git.run", "What changed", {"folder": "~/Projects/my-repo", "do": "what changed"}, "t"),
  S("a", "ai.ask", "Write the message", {"prompt": "Write a one-line commit message for these changes:\n{{ $json.stdout }}", "into": "answer"}, "g"),
  notify("n", "Show me", "Commit message", "{{ $json.answer }}", "a"))
T("safe-ai-address", "AI", "A web address for the AI on this computer that hides private data and keys before the model sees the text.", "An AI address that hides private data",
  hook("ask-ai"),
  S("g", "ai.guard", "Hide what is private", {"text": "{{ $json.body.text }}", "then": "hide it and carry on", "into": "clean", "injection": False}, "t"),
  S("a", "ai.ask", "Answer", {"prompt": "{{ $json.clean }}", "into": "answer"}, "g"),
  S("r", "flow.respond", "Answer the caller", {"status": 200, "body": {"answer": "{{ $json.answer }}"}}, "a"))
T("plan-my-day", "AI", "Each morning, A.T.O.M in JoyCreate looks at your calendar and suggests a plan for the day.", "A.T.O.M plans my day",
  daily("08:00"),
  S("c", "joy.tool", "Read my calendar", {"tool": "calendar_upcoming", "args": {"days": 1}, "into": "result"}, "t"),
  S("a", "ai.atom", "Ask A.T.O.M", {"request": "Suggest a short plan for my day from these events: {{ $json.result }}", "into": "answer"}, "c"),
  notify("n", "Show me", "Today's plan", "{{ $json.answer }}", "a"))

# ---------------------------------------------------------------- Email
T("email-log", "Email", "Keeps a table of every email that arrives: who, what and when.", "Log incoming email in a table",
  S("t", "trigger.email", "A new email", {"folder": "INBOX", "every": 5}),
  S("a", "data.table", "Add it", {"table": "Email log", "do": "add a row", "fields": fields(sender="{{ $json.from }}", subject="{{ $json.subject }}", date="{{ $json.date }}")}, "t"))
T("email-keyword", "Email", "Tells you when an email arrives that mentions a word, such as invoice.", "Alert me on a word in an email",
  S("t", "trigger.email", "A new email with the word", {"folder": "INBOX", "containing": "invoice", "every": 5}),
  notify("n", "Tell me", "Email from {{ $json.from }}", "{{ $json.subject }}", "t"))
T("unread-digest", "Email", "At five each afternoon, shows you the subjects of the emails you have not read.", "Afternoon list of unread email",
  daily("17:00"),
  S("r", "email.read", "Read the unread", {"folder": "INBOX", "which": "unread", "most": 20}, "t"),
  S("a", "data.aggregate", "Put them in one list", {"into": "subjects", "field": "subject"}, "r"),
  notify("n", "Show me", "Unread email", "{{ $json.subjects.join(' · ') }}", "a"))
T("away-reply", "Email", "While you are away, answers each sender once to say when you are back.", "Reply once while I am away",
  S("t", "trigger.email", "A new email", {"folder": "INBOX", "every": 10}),
  S("d", "data.dedupe", "Only once per sender", {"field": "from", "remember": True}, "t"),
  S("m", "email.send", "Send the reply", {"to": "{{ $json.from }}", "subject": "Re: {{ $json.subject }}", "body": "Thank you for your email. I am away until Monday and will answer then."}, "d"))
T("email-summary", "AI", "Has the AI on this computer tell you in one sentence what each new email is about.", "One-line summary of each email",
  S("t", "trigger.email", "A new email", {"folder": "INBOX", "every": 5}),
  S("a", "ai.ask", "Summarize", {"prompt": "In one sentence, what is this email about and what does it want from me?\n\nSubject: {{ $json.subject }}\n{{ $json.text }}", "into": "answer"}, "t"),
  notify("n", "Tell me", "{{ $json.from }}", "{{ $json.answer }}", "a"))
T("gmail-to-slack", "Email", "Posts your important unread Gmail into a Slack channel.", "Important Gmail to Slack",
  when_app("A new important email", "Gmail", "List messages", search="is:unread is:important", most="10"),
  call("s", "Post it", "Slack", "Send a message", "t", channel="#inbox", text="New important email: {{ $json.snippet }}"))
T("welcome-email", "Email", "A sign-up form that sends a welcome email and keeps the address in a table.", "Sign-up form with a welcome email",
  form("join", "Join us", "name: Your name *\nemail: Email (email) *", "Welcome! Look for an email from us."),
  S("a", "data.table", "Keep the address", {"table": "Members", "do": "add or change", "field": "email", "equals": "{{ $json.email }}", "fields": fields(email="{{ $json.email }}", name="{{ $json.name }}")}, "t"),
  S("m", "email.send", "Welcome them", {"to": "{{ $json.email }}", "subject": "Welcome, {{ $json.name }}", "body": "Thank you for joining. We are glad you are here."}, "a"))

# ---------------------------------------------------------------- Sales
T("lead-to-hubspot", "Sales", "A lead form: each lead becomes a HubSpot contact and your team hears about it in Slack.", "Lead form to HubSpot",
  form("lead", "Talk to us", "first_name: First name *\nlast_name: Last name *\nemail: Email (email) *", "Thank you. We will be in touch."),
  call("h", "Add the contact", "HubSpot", "Add a contact", "t", email="{{ $json.email }}", first_name="{{ $json.first_name }}", last_name="{{ $json.last_name }}"),
  call("s", "Tell the team", "Slack", "Send a message", "h", channel="#sales", text="New lead: {{ $('The form').first().first_name }} {{ $('The form').first().last_name }}"))
T("lead-to-pipedrive", "Sales", "A lead form: each lead becomes a person and a deal in Pipedrive.", "Lead form to Pipedrive",
  form("deal", "Tell us what you need", "name: Your name *\nemail: Email (email) *\nneed: What do you need? (long)", "Thank you."),
  call("p", "Add the person", "Pipedrive", "Add a person", "t", name="{{ $json.name }}", email="{{ $json.email }}"),
  call("d", "Open a deal", "Pipedrive", "Add a deal", "p", title="{{ $('The form').first().name }}: {{ $('The form').first().need }}"))
T("payment-alert", "Sales", "Tells you the moment a new Stripe payment comes in.", "Tell me about each Stripe payment",
  when_app("A new payment", "Stripe", "List recent payments", most="10"),
  notify("n", "Tell me", "Payment received", "{{ $json.amount / 100 }} {{ $json.currency }}", "t"))
T("shopify-order-slack", "Sales", "Posts every new Shopify order into a Slack channel.", "Shopify orders to Slack",
  when_app("A new order", "Shopify", "List recent orders", shop="", most="20"),
  call("s", "Post it", "Slack", "Send a message", "t", channel="#orders", text="Order {{ $json.name }}: {{ $json.total_price }} {{ $json.currency }}"))
T("meeting-booked", "Sales", "Tells you when someone books a meeting with you on Calendly.", "Tell me when a meeting is booked",
  when_app("A meeting is booked", "Calendly", "List coming meetings", every=15, user_uri="", **{"from": "{{ $now }}"}, most="20"),
  notify("n", "Tell me", "Meeting booked", "{{ $json.name }} at {{ $json.start_time }}", "t"))
T("follow-up-later", "Sales", "When someone asks for information, sends it now and follows up by email three days later.", "Follow up after three days",
  form("info", "Get our price list", "name: Your name *\nemail: Email (email) *", "It is on its way."),
  S("m", "email.send", "Send the price list", {"to": "{{ $json.email }}", "subject": "Our price list", "body": "Hello {{ $json.name }}, here is the price list you asked for."}, "t"),
  S("w", "logic.wait", "Wait three days", {"seconds": 3, "unit": "days"}, "m"),
  S("f", "email.send", "Follow up", {"to": "{{ $('The form').first().email }}", "subject": "Any questions?", "body": "Hello {{ $('The form').first().name }}, did the price list answer your questions?"}, "w"))
T("big-deal-approval", "Sales", "A deal over 5,000 waits for your approval before the team is told to go ahead.", "Approve big deals first",
  hook("deal"),
  S("i", "logic.if", "Over 5,000?", {"left": "{{ $json.body.amount }}", "op": "is greater than", "right": "5000"}, "t"),
  S("q", "logic.approve", "Ask me", {"title": "Approve this deal?", "message": "{{ $json.body.customer }}: {{ $json.body.amount }}"}, "i.true"),
  call("s", "Tell the team", "Slack", "Send a message", ["q.approved", "i.false"], channel="#sales", text="Go ahead with the deal."))
T("typeform-to-sheet", "Sales", "Adds every new Typeform response to a Google Sheet.", "Typeform answers to a sheet",
  when_app("A new response", "Typeform", "List responses", form_id="", most="25"),
  call("s", "Add a row", "Google Sheets", "Add a row", "t", spreadsheet_id="", range="Sheet1!A1", row="{{ [$json.submitted_at, $json.response_id] }}"))
T("orders-table", "Sales", "Keeps a table on this computer of every WooCommerce order.", "WooCommerce orders in a table",
  when_app("A new order", "WooCommerce", "List recent orders", site="https://shop.example.com", most="20"),
  S("a", "data.table", "Add or update it", {"table": "Orders", "do": "add or change", "field": "order", "equals": "{{ $json.id }}", "fields": fields(order="{{ $json.id }}", total="{{ $json.total }}", status="{{ $json.status }}")}, "t"))
T("hot-lead", "Sales", "Reads what each lead wrote, sorts leads as hot, warm or cold, and tells you about the hot ones at once.", "Spot the hot leads",
  form("enquiry", "How can we help?", "name: Your name *\nemail: Email (email) *\nmessage: Your message (long) *", "Thank you."),
  S("c", "ai.classify", "How keen are they?", {"text": "{{ $json.message }}", "labels": "hot, warm, cold", "hint": "Hot means they want to buy soon or ask for a price or a call."}, "t"),
  S("a", "data.table", "Keep the lead", {"table": "Leads", "do": "add a row", "fields": fields(name="{{ $json.name }}", email="{{ $json.email }}", heat="{{ $json.category }}")}, "c"),
  S("i", "logic.if", "Hot?", {"left": "{{ $json.heat }}", "op": "equals", "right": "hot"}, "a"),
  notify("n", "Tell me now", "Hot lead", "{{ $json.name }} ({{ $json.email }})", "i.true"))

# ---------------------------------------------------------------- Support
T("support-form", "Support", "A support form that opens a Zendesk ticket for each request.", "Support form to Zendesk",
  form("support", "Get help", "email: Your email (email) *\nsubject: Subject *\nmessage: What is wrong? (long) *", "Thank you. We have your request."),
  call("z", "Open a ticket", "Zendesk", "Open a ticket", "t", subdomain="", subject="{{ $json.subject }}", text="{{ $json.message }}\n\nFrom: {{ $json.email }}"))
T("ticket-triage", "Support", "Reads each new Zendesk ticket, sorts it as billing, bug or how-to, and posts it in the right Slack channel.", "Send tickets to the right team",
  when_app("A new ticket", "Zendesk", "List open tickets", subdomain=""),
  S("c", "ai.classify", "What is it about?", {"text": "{{ $json.subject }}\n{{ $json.description }}", "labels": "billing, bug, how-to"}, "t"),
  S("w", "logic.switch", "Which team?", {"value": "{{ $json.category }}", "case1": "billing", "case2": "bug"}, "c"),
  call("b", "Tell billing", "Slack", "Send a message", "w.case1", channel="#billing", text="Ticket: {{ $json.subject }}"),
  call("g", "Tell engineering", "Slack", "Send a message", "w.case2", channel="#bugs", text="Ticket: {{ $json.subject }}"),
  call("h", "Tell support", "Slack", "Send a message", "w.else", channel="#support", text="Ticket: {{ $json.subject }}"))
T("urgent-text", "Support", "When your help desk calls this address with an urgent ticket, the person on call gets a text.", "Text me about urgent tickets",
  hook("ticket"),
  S("i", "logic.if", "Urgent?", {"left": "{{ $json.body.priority }}", "op": "equals", "right": "urgent"}, "t"),
  call("s", "Send the text", "Telnyx", "Send a text", "i.true", to="+1...", text="Urgent ticket: {{ $json.body.subject }}", **{"from": "+1..."}))
T("errors-to-linear", "Support", "Turns each new Sentry error into a Linear issue for the team.", "Sentry errors to Linear",
  when_app("A new error", "Sentry", "List a project's open issues", every=10, organization="", project=""),
  call("l", "Make an issue", "Linear", "Make an issue", "t", team_id="", title="{{ $json.title }}", details="{{ $json.permalink }}"))
T("feedback-form", "Support", "A feedback form: every answer is kept in a table, and a low rating is shown to you at once.", "Feedback form with a low-rating alert",
  form("feedback", "How did we do?", "rating: Rating (pick: 5, 4, 3, 2, 1) *\ncomment: Anything to add? (long)", "Thank you for telling us."),
  S("a", "data.table", "Keep it", {"table": "Feedback", "do": "add a row", "fields": fields(rating="{{ $json.rating }}", comment="{{ $json.comment }}")}, "t"),
  S("i", "logic.if", "Low?", {"left": "{{ $json.rating }}", "op": "is at most", "right": "2"}, "a"),
  notify("n", "Tell me", "Low rating: {{ $json.rating }}", "{{ $json.comment }}", "i.true"))
T("monitor-down", "Support", "Checks your UptimeRobot monitors and sends a phone notification when one is down.", "Phone alert when a monitor is down",
  every(5, "minutes"),
  call("u", "Read the monitors", "UptimeRobot", "List monitors", "t"),
  S("f", "data.filter", "Only the ones that are down", {"left": "{{ $json.status }}", "op": "equals", "right": "9"}, "u"),
  call("n", "Notify my phone", "ntfy", "Publish a notification", "f", server="https://ntfy.sh", topic="my-topic", text="{{ $json.friendly_name }} is down"))

# ---------------------------------------------------------------- Marketing
T("rss-to-mastodon", "Marketing", "Posts each new entry of your blog's feed to Mastodon.", "Blog posts to Mastodon",
  S("t", "trigger.rss", "A new post", {"url": "https://example.com/feed.xml", "every": 30}),
  call("m", "Post it", "Mastodon", "Post a status", "t", instance="https://mastodon.social", text="{{ $json.title }} {{ $json.link }}"))
T("blog-to-linkedin", "Marketing", "Drafts a LinkedIn post for each new blog post and publishes it only after you approve the words.", "Blog posts to LinkedIn, with approval",
  S("t", "trigger.rss", "A new post", {"url": "https://example.com/feed.xml", "every": 30}),
  S("a", "ai.ask", "Draft the post", {"prompt": "Write a LinkedIn post of at most 80 words about this article. End with the link.\nTitle: {{ $json.title }}\nSummary: {{ $json.summary }}\nLink: {{ $json.link }}", "into": "answer"}, "t"),
  S("q", "logic.approve", "Let me read it", {"title": "Post this on LinkedIn?", "message": "{{ $json.answer }}"}, "a"),
  call("l", "Post it", "LinkedIn", "Post as yourself", "q.approved", person_id="", text="{{ $json.answer }}"))
T("post-from-form", "Marketing", "A form for posting to X. The words are checked for keys and private data before anything is posted.", "Post to X from a form, checked first",
  form("post", "Post to X", "message: What to post (long) *", "Checked and posted."),
  S("g", "ai.guard", "Check it", {"text": "{{ $json.message }}", "injection": False, "max_chars": 280}, "t"),
  call("x", "Post it", "X (Twitter)", "Post", "g", text="{{ $json.message }}"),
  notify("n", "Tell me why not", "Not posted", "The post holds {{ $json.guard.why }}.", "g.blocked"))
T("newsletter-signup", "Marketing", "A newsletter sign-up form that adds each address to your Mailchimp list.", "Newsletter sign-up to Mailchimp",
  form("newsletter", "Get our newsletter", "email: Email (email) *", "You are on the list."),
  call("m", "Add the subscriber", "Mailchimp", "Add a subscriber", "t", data_center="us1", list_id="", email="{{ $json.email }}", status="subscribed"))
T("idea-to-draft", "Marketing", "Type an idea into a form; the AI writes a first draft and saves it as a WordPress draft.", "Turn an idea into a blog draft",
  form("idea", "A blog idea", "title: Working title *\nidea: The idea (long) *", "A draft is being written."),
  S("a", "ai.ask", "Write the draft", {"prompt": "Write a blog post of about 400 words.\nTitle: {{ $json.title }}\nIdea: {{ $json.idea }}", "into": "text", "max_tokens": 2000}, "t"),
  call("w", "Save as a draft", "WordPress", "Write a post (draft)", "a", site="https://example.com", title="{{ $json.title }}", content="{{ $json.text }}"))
T("content-ideas", "Marketing", "Each Monday, the AI suggests five things to write about and saves them as a page in Notion.", "Weekly content ideas in Notion",
  weekly("09:00", "mon", "Monday at 9"),
  S("a", "ai.ask", "Think of five", {"prompt": "Suggest five blog post ideas for a small business that makes workflow software. One line each.", "into": "answer", "temperature": 0.8}, "t"),
  call("n", "Save them", "Notion", "Add a page to a database", "a", database_id="", title="Content ideas {{ $now }}"))
T("newsletter-draft", "Marketing", "Each Friday, turns the week's feed entries into a short newsletter, and sends it once you approve it.", "A weekly newsletter, sent after you approve",
  weekly("10:00", "fri", "Friday at 10"),
  S("f", "rss.read", "This week's posts", {"url": "https://example.com/feed.xml", "only_new": True, "most": 10}, "t"),
  S("g", "data.aggregate", "Put them together", {"into": "titles", "field": "title"}, "f"),
  S("a", "ai.ask", "Write it", {"prompt": "Write a friendly newsletter of at most 150 words that introduces these posts:\n{{ $json.titles.join('\\n') }}", "into": "answer"}, "g"),
  S("q", "logic.approve", "Let me read it", {"title": "Send this newsletter?", "message": "{{ $json.answer }}"}, "a"),
  S("m", "email.send", "Send it", {"to": "list@example.com", "subject": "This week", "body": "{{ $json.answer }}"}, "q.approved"))

# ---------------------------------------------------------------- Money
T("daily-sales", "Money", "At six each evening, adds up the day's Stripe payments and shows you the total.", "Today's sales total",
  daily("18:00"),
  call("s", "Read the payments", "Stripe", "List recent payments", "t", most="100"),
  S("u", "data.summary", "Add them up", {"field": "amount", "how": "sum"}, "s"),
  notify("n", "Show me", "Sales", "{{ $json.sum / 100 }} from the latest payments.", "u"))
T("expense-form", "Money", "A form for logging an expense; each one becomes a row in a Google Sheet.", "Log expenses to a sheet",
  form("expense", "Log an expense", "what: What was it? *\namount: Amount (number) *\nday: Date (date)", "Logged."),
  call("s", "Add a row", "Google Sheets", "Add a row", "t", spreadsheet_id="", range="Sheet1!A1", row="{{ [$json.day, $json.what, $json.amount] }}"))
T("unpaid-invoices", "Money", "Each morning, reminds you of the invoices in your table that are still unpaid.", "Remind me of unpaid invoices",
  daily("09:00"),
  S("f", "data.table", "Find the unpaid", {"table": "Invoices", "do": "find rows", "field": "status", "equals": "unpaid"}, "t"),
  notify("n", "Remind me", "Unpaid: {{ $json.vendor }}", "{{ $json.total }}, due {{ $json.due }}", "f"))
T("exchange-rate", "Money", "Each morning, shows you today's rate from US dollars to euros.", "Today's exchange rate",
  daily("08:30"),
  S("g", "http.request", "Get the rates", {"method": "GET", "url": "https://open.er-api.com/v6/latest/USD"}, "t"),
  notify("n", "Show me", "Dollar to euro", "1 USD = {{ $json.body.rates.EUR }} EUR", "g"))
T("renewal-reminders", "Money", "Keeps an eye on a table of your subscriptions and reminds you the day one renews.", "Subscription renewal reminders",
  daily("09:00"),
  S("d", "data.date", "Today", {"value": "", "format": "%Y-%m-%d", "into": "today"}, "t"),
  S("f", "data.table", "What renews today", {"table": "Subscriptions", "do": "find rows", "field": "renews", "equals": "{{ $json.today }}"}, "d"),
  notify("n", "Remind me", "Renews today", "{{ $json.name }}: {{ $json.price }}", "f"))
T("price-drop", "Money", "Checks a price twice a day and tells you when it falls under the amount you set.", "Tell me when a price drops",
  every(12, "hours"),
  S("g", "http.request", "Get the price", {"method": "GET", "url": "https://example.com/api/product/42"}, "t"),
  S("i", "logic.if", "Under my price?", {"left": "{{ $json.body.price }}", "op": "is less than", "right": "50"}, "g"),
  notify("n", "Tell me", "Price drop", "It is now {{ $json.body.price }}.", "i.true"))

# ---------------------------------------------------------------- Developer
T("github-issues-slack", "Developer", "Posts each new GitHub issue of a repository into a Slack channel.", "New GitHub issues to Slack",
  when_app("A new issue", "GitHub", "List open issues", owner="", repo=""),
  call("s", "Post it", "Slack", "Send a message", "t", channel="#dev", text="New issue #{{ $json.number }}: {{ $json.title }} {{ $json.html_url }}"))
T("deploy-hook", "Developer", "A web address protected by a secret: calling it pulls the newest code and runs your build.", "Deploy when a web address is called",
  hook("deploy", secret="change-me", method="POST"),
  S("g", "git.run", "Pull the newest code", {"folder": "~/Projects/my-site", "do": "pull"}, "t"),
  S("b", "sys.command", "Build it", {"program": "make", "args": ["build"], "folder": "~/Projects/my-site", "timeout": 900}, "g"),
  S("r", "flow.respond", "Say how it went", {"status": 200, "body": {"built": True}}, "b"))
T("nightly-tests", "Developer", "Runs your project's tests every night and tells you only when they fail.", "Run the tests every night",
  daily("02:00"),
  S("c", "sys.command", "Run the tests", {"program": "make", "args": ["test"], "folder": "~/Projects/my-repo", "timeout": 1800, "fail": False}, "t"),
  S("i", "logic.if", "Did they fail?", {"left": "{{ $json.code }}", "op": "does not equal", "right": "0"}, "c"),
  notify("n", "Tell me", "The tests failed", "{{ $json.stderr }}", "i.true"))
T("git-autosave", "Developer", "Every half hour, saves whatever changed in a folder as a git commit, so nothing is lost.", "Save my work to git every half hour",
  every(30, "minutes"),
  S("g", "git.run", "Save everything", {"folder": "~/Projects/my-repo", "do": "save everything (commit)", "message": "Autosave {{ $now }}"}, "t"))
T("error-log-watch", "Developer", "Watches a log file and tells you when a line with ERROR is written to it.", "Tell me about errors in a log",
  S("t", "trigger.watch", "The log changes", {"what": "a file's contents change", "path": "~/Projects/my-app/app.log", "containing": "ERROR"}),
  notify("n", "Tell me", "Error in the log", "{{ $json.line }}", "t"))
T("bug-form-gitlab", "Developer", "A bug report form that opens a GitLab issue for each report.", "Bug reports to GitLab",
  form("bug", "Report a bug", "title: What went wrong? *\nsteps: How can we see it? (long) *", "Thank you. The bug is filed."),
  call("g", "Make an issue", "GitLab", "Make an issue", "t", server="https://gitlab.com", project="group%2Fproject", title="{{ $json.title }}", details="{{ $json.steps }}"))
T("email-to-jira", "Developer", "An email with [bug] in it becomes a Jira issue.", "Bug emails to Jira",
  S("t", "trigger.email", "An email with [bug]", {"folder": "INBOX", "containing": "[bug]", "every": 5}),
  call("j", "Make an issue", "Jira", "Make an issue", "t", site="", project="PROJ", summary="{{ $json.subject }}", details="{{ $json.text }}", type="Bug"))
T("database-report", "Developer", "Each morning, counts yesterday's new rows in a database table and shows you the number.", "A morning number from the database",
  daily("08:00"),
  S("q", "db.postgres", "Count the rows", {"query": "select count(*) as n from orders where created_at > now() - interval '1 day'", "values": [], "how": "once"}, "t"),
  notify("n", "Show me", "Orders yesterday", "{{ $json.n }}", "q"))
T("other-computer-check", "Developer", "Every hour, asks another computer running Joy Flow how busy it is and warns you if it does not answer.", "Check on another computer",
  every(1, "hours", "Every hour"),
  S("r", "remote.run", "Ask it", {"do": "run one step there", "step": "sys.command", "params": {"program": "uptime"}, "timeout": 60}, "t"),
  S("w", "file.write", "Keep the answer", {"path": "~/Documents/other-computer.log", "content": "{{ $now }} {{ $json.stdout }}", "how": "add to the end"}, "r"))
T("failed-deploy-issue", "Developer", "When a workflow that deploys fails, opens a GitHub issue with the error so it is not forgotten.", "Open an issue when a deploy fails",
  S("t", "trigger.error", "A workflow failed", {"workflow": "Deploy when a web address is called"}),
  call("g", "Open an issue", "GitHub", "Create an issue", "t", owner="", repo="", title="Deploy failed", body="{{ $json.error }}"))

# ---------------------------------------------------------------- Team
T("standup-reminder", "Team", "Each weekday morning, reminds the team's Slack channel that the stand-up is about to start.", "Stand-up reminder",
  weekly("09:15", "mon,tue,wed,thu,fri", "Weekdays at 9:15"),
  call("s", "Remind the channel", "Slack", "Send a message", "t", channel="#team", text="Stand-up in 15 minutes."))
T("request-to-trello", "Team", "A request form for the team: each request becomes a Trello card.", "Requests to Trello",
  form("request", "Ask the team", "title: What do you need? *\ndetails: Details (long)", "Thank you. It is on the board."),
  call("c", "Add a card", "Trello", "Add a card", "t", list_id="", name="{{ $json.title }}", details="{{ $json.details }}", key=""))
T("notes-to-notion", "Team", "A form for meeting notes that files each set of notes as a page in Notion.", "Meeting notes to Notion",
  form("notes", "Meeting notes", "title: Meeting *\nnotes: Notes (long) *", "Filed."),
  call("n", "File the page", "Notion", "Add a page to a database", "t", database_id="", title="{{ $json.title }}"))
T("calendar-to-slack", "Team", "Each morning, posts today's calendar events into a Slack channel.", "Today's calendar in Slack",
  daily("08:00"),
  call("c", "Read the calendar", "Google Calendar", "List coming events", "t", calendar_id="primary", **{"from": "{{ $now }}"}, most="10"),
  S("a", "data.aggregate", "Put them in one list", {"into": "events", "field": "summary"}, "c"),
  call("s", "Post them", "Slack", "Send a message", "a", channel="#team", text="Today: {{ $json.events.join(', ') }}"))
T("email-to-asana", "Team", "An email sent to a tasks folder becomes an Asana task.", "Emails to Asana tasks",
  S("t", "trigger.email", "A new email", {"folder": "Tasks", "every": 5}),
  call("a", "Add the task", "Asana", "Add a task", "t", name="{{ $json.subject }}", notes="{{ $json.text }}", project_id=""))
T("alert-to-teams", "Team", "A web address that posts whatever is sent to it into a Microsoft Teams channel.", "Alerts to Microsoft Teams",
  hook("alert", respond="at once"),
  call("m", "Post it", "Microsoft Teams", "Send a message (incoming webhook)", "t", webhook_url="https://...webhook.office.com/...", text="{{ $json.body.message }}"))
T("time-off-request", "Team", "A time-off form: the request waits for a yes or no, and the person is emailed the answer.", "Time-off requests with approval",
  form("time-off", "Ask for time off", "name: Your name *\nemail: Email (email) *\ndates: Which days? *", "Thank you. You will get an email with the answer."),
  S("q", "logic.approve", "Decide", {"title": "Time off for {{ $json.name }}?", "message": "{{ $json.dates }}"}, "t"),
  S("y", "email.send", "Say yes", {"to": "{{ $json.email }}", "subject": "Time off approved", "body": "Your time off for {{ $json.dates }} is approved."}, "q.approved"),
  S("n", "email.send", "Say no", {"to": "{{ $json.email }}", "subject": "Time off", "body": "Sorry, your request for {{ $json.dates }} could not be approved. Let's talk."}, "q.declined"))

# ---------------------------------------------------------------- Home
T("lights-evening", "Home", "Turns on the living room lights every evening through Home Assistant.", "Lights on in the evening",
  daily("18:30"),
  call("h", "Turn them on", "Home Assistant", "Call a service", "t", address="http://homeassistant.local:8123", domain="light", service="turn_on", entity_id="light.living_room"))
T("too-warm", "Home", "Checks a temperature sensor every ten minutes and sends your phone a note when it is too warm.", "Warn me when it gets too warm",
  every(10, "minutes"),
  call("h", "Read the sensor", "Home Assistant", "Read a state", "t", address="http://homeassistant.local:8123", entity_id="sensor.temperature"),
  S("i", "logic.if", "Over 28?", {"left": "{{ $json.state }}", "op": "is greater than", "right": "28"}, "h"),
  call("n", "Notify my phone", "ntfy", "Publish a notification", "i.true", server="https://ntfy.sh", topic="my-topic", text="It is {{ $json.state }} degrees inside."))
T("activity-log", "Home", "Keeps a table of your Strava activities on your own computer.", "My Strava activities in a table",
  when_app("A new activity", "Strava", "List my activities", every=60),
  S("a", "data.table", "Add it", {"table": "Activities", "do": "add or change", "field": "activity", "equals": "{{ $json.id }}", "fields": fields(activity="{{ $json.id }}", name="{{ $json.name }}", metres="{{ $json.distance }}", day="{{ $json.start_date }}")}, "t"))
T("lights-off-night", "Home", "Turns the lights off at midnight, in case someone forgot.", "Lights off at midnight",
  daily("00:00", "Every night at midnight"),
  call("h", "Turn them off", "Home Assistant", "Call a service", "t", address="http://homeassistant.local:8123", domain="light", service="turn_off", entity_id="light.living_room"))

# ---------------------------------------------------------------- Data
T("signups-once", "Data", "Takes sign-ups from a web address and keeps each email address only once.", "Keep each sign-up once",
  hook("signup"),
  S("s", "data.set", "Pick the address", {"fields": fields(email="{{ $json.body.email }}"), "keep": False}, "t"),
  S("d", "data.dedupe", "Seen before?", {"field": "email", "remember": True}, "s"),
  S("a", "data.table", "Keep it", {"table": "Signups", "do": "add a row", "fields": fields(email="{{ $json.email }}")}, "d"))
T("table-export", "Data", "Each Friday, saves one of your tables as a CSV file you can open in a spreadsheet.", "Export a table to CSV every week",
  weekly("17:00", "fri", "Friday at 5 PM"),
  S("f", "data.table", "Read the rows", {"table": "Customers", "do": "find rows", "limit": 100000}, "t"),
  S("c", "data.csv", "Make CSV text", {"how": "items to text", "field": "text"}, "f"),
  S("w", "file.write", "Save the file", {"path": "~/Documents/customers.csv", "content": "{{ $json.text }}", "how": "replace"}, "c"))
T("sheet-to-table", "Data", "Every hour, copies the rows of a Google Sheet into a table on this computer, updating rows it already has.", "Mirror a Google Sheet in a table",
  every(1, "hours", "Every hour"),
  call("s", "Read the sheet", "Google Sheets", "Read rows", "t", spreadsheet_id="", range="Sheet1!A1:D100"),
  S("a", "data.table", "Add or update", {"table": "From the sheet", "do": "add or change", "field": "email", "equals": "{{ $json.email }}", "whole": True}, "s"))
T("feedback-average", "Data", "Each Monday, works out last week's average rating from your feedback table.", "Weekly average rating",
  weekly("09:00", "mon", "Monday at 9"),
  S("f", "data.table", "Read the feedback", {"table": "Feedback", "do": "find rows", "limit": 10000}, "t"),
  S("s", "data.summary", "Average the ratings", {"field": "rating", "how": "average"}, "f"),
  notify("n", "Show me", "Average rating", "{{ $json.average }}", "s"))
T("airtable-backup", "Data", "Each night, saves the records of an Airtable table as a JSON file on this computer.", "Back up an Airtable table",
  daily("01:00"),
  call("a", "Read the records", "Airtable", "List records", "t", base_id="", table=""),
  S("g", "data.aggregate", "Put them in one list", {"into": "records"}, "a"),
  S("j", "data.json", "Make JSON text", {"how": "data to text", "field": "records", "into": "text"}, "g"),
  S("w", "file.write", "Save the file", {"path": "~/Backups/airtable.json", "content": "{{ $json.text }}", "how": "replace"}, "j"))
T("supabase-intake", "Data", "A form whose answers are added as rows to a Supabase table.", "Form answers to Supabase",
  form("intake", "Tell us about you", "name: Your name *\nemail: Email (email) *", "Saved."),
  call("s", "Add the row", "Supabase", "Add a row", "t", project_url="https://xyz.supabase.co", table="people", key="", row="{{ $json }}"))

# ---------------------------------------------------------------- Safety
T("check-before-send", "Safety", "A web address for outgoing messages: text with private data or keys is held back, the rest goes to Slack.", "Check messages before they leave",
  hook("outgoing"),
  S("g", "ai.guard", "Check the words", {"text": "{{ $json.body.text }}", "injection": False}, "t"),
  call("s", "Send it", "Slack", "Send a message", "g", channel="#general", text="{{ $json.body.text }}"),
  S("w", "file.write", "Note what was held back", {"path": "~/Documents/held-back.log", "content": "{{ $now }} held back: {{ $json.guard.why }}\n", "how": "add to the end"}, "g.blocked"))
T("approve-commands", "Safety", "A web address that can ask this computer to run a command, but only after you approve each one.", "Approve a command before it runs",
  hook("run", secret="change-me"),
  S("q", "logic.approve", "Ask me", {"title": "Run this command?", "message": "{{ $json.body.program }}"}, "t"),
  S("c", "sys.command", "Run it", {"program": "{{ $json.body.program }}", "args": [], "timeout": 120}, "q.approved"),
  S("r", "flow.respond", "Say it was declined", {"status": 403, "body": {"ran": False}}, "q.declined"))
T("failure-to-phone", "Safety", "When any workflow fails, sends a notification to your phone.", "Failures to my phone",
  S("t", "trigger.error", "A workflow failed", {}),
  call("n", "Notify my phone", "ntfy", "Publish a notification", "t", server="https://ntfy.sh", topic="my-topic", text="{{ $json.workflow }} failed: {{ $json.error }}"))
T("usb-log", "Safety", "Keeps a log of every USB drive plugged into or removed from this computer.", "Log every USB drive",
  S("t", "trigger.watch", "A USB drive comes or goes", {"what": "a USB drive is plugged in or removed", "only": "either"}),
  S("w", "file.write", "Write it down", {"path": "~/Documents/usb.log", "content": "{{ $now }} {{ $json.event }} {{ $json.name }}\n", "how": "add to the end"}, "t"))
T("startup-check", "Safety", "When the computer starts, checks that your backup drive folder is there and warns you if it is not.", "Check my backup when the computer starts",
  S("t", "trigger.start", "The computer starts", {}),
  S("l", "sys.command", "Look for the backup", {"program": "ls", "args": ["~/Backups"], "fail": False}, "t"),
  S("i", "logic.if", "Missing?", {"left": "{{ $json.code }}", "op": "does not equal", "right": "0"}, "l"),
  notify("n", "Warn me", "Backup folder missing", "~/Backups could not be read.", "i.true"))

json.dump(out, open(sys.argv[2], "w"), indent=1, ensure_ascii=False)
print(len(out), "templates written")
