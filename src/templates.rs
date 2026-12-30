//! Ready-made workflows to start from. Each is written as the same simple plan the
//! plain-English builder makes, so they are checked and laid out the same way.
use serde_json::{json, Value};

/// Every template: (id, group, what it does, the plan). The first ones are written here;
/// the larger part is in templates_more.json, written by tools/make_templates.py.
fn all() -> Vec<(String, String, String, Value)> {
    let mut all: Vec<(String, String, String, Value)> = first().into_iter().map(|(id, group, about, plan)| (id.to_string(), group.to_string(), about.to_string(), plan)).collect();
    let more: Vec<Value> = serde_json::from_str(include_str!("templates_more.json")).expect("templates_more.json");
    all.extend(more.into_iter().map(|t| (crate::expr::text(&t["id"]), crate::expr::text(&t["group"]), crate::expr::text(&t["about"]), t["plan"].clone())));
    all
}

fn first() -> Vec<(&'static str, &'static str, &'static str, Value)> {
    vec![
        ("morning-brief", "Everyday", "Each morning, reads a news feed and shows you the five newest headlines.", json!({"name": "Morning headlines", "steps": [
            {"id": "t", "type": "trigger.schedule", "name": "Every morning at 8", "params": {"mode": "daily", "time": "08:00", "catch_up": true}},
            {"id": "f", "type": "rss.read", "name": "Read the feed", "params": {"url": "https://hnrss.org/frontpage", "only_new": false, "most": 5}, "after": "t"},
            {"id": "a", "type": "data.aggregate", "name": "Put them in one list", "params": {"into": "news", "field": "title"}, "after": "f"},
            {"id": "n", "type": "sys.notify", "name": "Show me", "params": {"title": "This morning", "body": "{{ $json.news.join(' · ') }}"}, "after": "a"}]})),
        ("tidy-downloads", "Files", "When a PDF lands in Downloads, moves it to Documents/PDFs.", json!({"name": "Tidy my Downloads", "steps": [
            {"id": "t", "type": "trigger.files", "name": "A new file in Downloads", "params": {"folder": "~/Downloads", "events": "added", "every": 10}},
            {"id": "i", "type": "logic.if", "name": "Is it a PDF?", "params": {"left": "{{ $json.name }}", "op": "ends with", "right": ".pdf"}, "after": "t"},
            {"id": "m", "type": "file.manage", "name": "Move it to PDFs", "params": {"how": "move", "path": "{{ $json.path }}", "to": "~/Documents/PDFs/{{ $json.name }}"}, "after": "i.true"}]})),
        ("usb-backup", "Files", "When a USB drive is plugged in, copies your Documents folder onto it.", json!({"name": "Back up to a USB drive", "steps": [
            {"id": "t", "type": "trigger.watch", "name": "A USB drive is plugged in", "params": {"what": crate::watch::WHAT[0], "only": "plugged in / connected / started"}},
            {"id": "c", "type": "sys.command", "name": "Copy Documents onto it", "params": {"program": "cp", "args": ["-r", "~/Documents", "{{ $json.path }}/Documents-backup"], "timeout": 3600}, "after": "t"},
            {"id": "n", "type": "sys.notify", "name": "Tell me", "params": {"title": "Backup done", "body": "Documents were copied to {{ $('A USB drive is plugged in').first().name }}"}, "after": "c"}]})),
        ("site-watch", "Web", "Every 15 minutes, checks that a website answers and tells you when it doesn't.", json!({"name": "Is my website up?", "steps": [
            {"id": "t", "type": "trigger.schedule", "name": "Every 15 minutes", "params": {"mode": "every", "every": 15, "unit": "minutes"}},
            {"id": "g", "type": "http.request", "name": "Call the site", "params": {"method": "GET", "url": "https://example.com", "fail": false, "timeout": 20}, "after": "t"},
            {"id": "i", "type": "logic.if", "name": "Did it fail?", "params": {"left": "{{ $json.status }}", "op": "is at least", "right": "400"}, "after": "g"},
            {"id": "n", "type": "sys.notify", "name": "Warn me", "params": {"title": "Website trouble", "body": "It answered {{ $json.status }}"}, "after": "i.true"},
            {"id": "w", "type": "file.write", "name": "Note it down", "params": {"path": "~/Documents/outages.log", "content": "{{ $now }} status {{ $json.status }}\n", "how": "add to the end"}, "after": "i.true"}]})),
        ("contact-form", "Web", "A small web form of your own; each answer is saved to a table file and shown to you.", json!({"name": "Contact form", "steps": [
            {"id": "t", "type": "trigger.form", "name": "The form", "params": {"path": "contact", "title": "Get in touch", "fields": "name: Your name *\nemail: Email (email) *\nmessage: Message (long)"}},
            {"id": "w", "type": "file.write", "name": "Save the answer", "params": {"path": "~/Documents/contacts.csv", "content": "{{ $json.name }},{{ $json.email }},{{ $json.message }}\n", "how": "add to the end"}, "after": "t"},
            {"id": "n", "type": "sys.notify", "name": "Tell me", "params": {"title": "New message from {{ $json.name }}", "body": "{{ $json.message }}"}, "after": "w"}]})),
        ("sales-report", "Data", "Each Monday, adds up a sales table per region and writes a report file.", json!({"name": "Weekly sales report", "steps": [
            {"id": "t", "type": "trigger.schedule", "name": "Mondays at 9", "params": {"mode": "weekly", "time": "09:00", "days": "mon", "catch_up": true}},
            {"id": "r", "type": "file.read", "name": "Read the sales file", "params": {"path": "~/Documents/sales.csv", "as": "text", "into": "text"}, "after": "t"},
            {"id": "c", "type": "data.csv", "name": "Turn it into rows", "params": {"how": "text to items", "field": "text"}, "after": "r"},
            {"id": "s", "type": "data.summary", "name": "Add up per region", "params": {"field": "amount", "how": "sum", "group": "region"}, "after": "c"},
            {"id": "o", "type": "data.csv", "name": "Back into a table", "params": {"how": "items to text", "field": "text"}, "after": "s"},
            {"id": "w", "type": "file.write", "name": "Write the report", "params": {"path": "~/Documents/sales-report.csv", "content": "{{ $json.text }}"}, "after": "o"}]})),
        ("sort-mail", "AI", "When an email arrives, the AI sorts it as urgent, normal or junk and tells you about the urgent ones.", json!({"name": "Sort my mail with AI", "steps": [
            {"id": "t", "type": "trigger.email", "name": "A new email", "params": {"folder": "INBOX", "every": 5}},
            {"id": "c", "type": "ai.classify", "name": "What kind is it?", "params": {"text": "{{ $json.subject }}\n{{ $json.text }}", "labels": "urgent, normal, junk", "into": "kind"}, "after": "t"},
            {"id": "i", "type": "logic.if", "name": "Urgent?", "params": {"left": "{{ $json.kind }}", "op": "equals", "right": "urgent"}, "after": "c"},
            {"id": "n", "type": "sys.notify", "name": "Tell me now", "params": {"title": "Urgent mail from {{ $json.from }}", "body": "{{ $json.subject }}"}, "after": "i.true"}]})),
        ("notes-summary", "AI", "Reads every text file in a folder, has the AI sum each up in a sentence, and saves them in one file.", json!({"name": "Summarize my notes", "steps": [
            {"id": "t", "type": "trigger.manual", "name": "Run by hand", "params": {}},
            {"id": "l", "type": "file.list", "name": "The notes", "params": {"folder": "~/Notes", "pattern": ".txt"}, "after": "t"},
            {"id": "r", "type": "file.read", "name": "Read each", "params": {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "after": "l"},
            {"id": "a", "type": "ai.ask", "name": "One sentence each", "params": {"prompt": "Sum this note up in one sentence:\n\n{{ $json.text }}", "into": "summary"}, "after": "r"},
            {"id": "g", "type": "data.aggregate", "name": "All together", "params": {"into": "all", "field": "summary"}, "after": "a"},
            {"id": "w", "type": "file.write", "name": "Save them", "params": {"path": "~/Notes/summary.txt", "content": "{{ $json.all.join('\\n') }}"}, "after": "g"}]})),
        ("ask-first", "Safety", "A web address that only does its work after you approve it on the Approvals page.", json!({"name": "Ask me first", "steps": [
            {"id": "t", "type": "trigger.webhook", "name": "When the address is called", "params": {"path": "ask-first", "respond": "at once"}},
            {"id": "q", "type": "logic.approve", "name": "Ask me", "params": {"title": "Run this request?", "message": "{{ $json.body }}", "timeout_hours": 24}, "after": "t"},
            {"id": "y", "type": "sys.notify", "name": "Do the work", "params": {"title": "Approved", "body": "The request went ahead."}, "after": "q.approved"},
            {"id": "n", "type": "sys.notify", "name": "Say it was declined", "params": {"title": "Declined", "body": "The request was dropped."}, "after": "q.declined"}]})),
        ("page-price", "Web", "Opens a web page in the Browser each day, reads a price off it, and tells you when it changes.", json!({"name": "Watch a price on a page", "steps": [
            {"id": "t", "type": "trigger.schedule", "name": "Every day at noon", "params": {"mode": "daily", "time": "12:00"}},
            {"id": "b", "type": "browser.page", "name": "Read the price", "params": {"steps": "open https://example.com\nread h1 as price"}, "after": "t"},
            {"id": "m", "type": "data.memory", "name": "What was it last time?", "params": {"how": "read", "key": "price", "into": "before"}, "after": "b"},
            {"id": "i", "type": "logic.if", "name": "Changed?", "params": {"left": "{{ $json.price }}", "op": "does not equal", "right": "{{ $json.before }}"}, "after": "m"},
            {"id": "s", "type": "data.memory", "name": "Remember the new one", "params": {"how": "write", "key": "price", "value": "{{ $json.price }}"}, "after": "i.true"},
            {"id": "n", "type": "sys.notify", "name": "Tell me", "params": {"title": "The price changed", "body": "It is now {{ $json.price }} (was {{ $json.before }})"}, "after": "s"}]})),
        ("helper-agent", "AI", "Give the AI agent a task in a form; it may read web pages and work in one folder, then answers.", json!({"name": "A helper that uses tools", "steps": [
            {"id": "t", "type": "trigger.form", "name": "Ask the helper", "params": {"path": "helper", "title": "What should I do?", "fields": "task: The task (long) *", "thanks": "Working on it. The answer will show as a notification."}},
            {"id": "a", "type": "ai.agent", "name": "The helper", "params": {"task": "{{ $json.task }}", "web": true, "folder": "~/Helper", "max_rounds": 8, "into": "answer"}, "after": "t"},
            {"id": "n", "type": "sys.notify", "name": "Show the answer", "params": {"title": "The helper is done", "body": "{{ $json.answer }}"}, "after": "a"}]})),
        ("safe-chat", "AI", "A chat page for the AI on this computer. Each message is checked first: private data, keys and attempts to redirect the AI never reach the model.", json!({"name": "A chat that checks before it answers", "steps": [
            {"id": "t", "type": "trigger.chat", "name": "A message arrives", "params": {"path": "assistant", "title": "Assistant", "hello": "Hello. What can I do for you?", "reply": "reply"}},
            {"id": "g", "type": "ai.guard", "name": "Check it first", "params": {"text": "{{ $json.message }}"}, "after": "t"},
            {"id": "a", "type": "ai.ask", "name": "Answer", "params": {"prompt": "{{ $json.message }}", "system": "You are a helpful assistant. Answer briefly and plainly.", "memory": "chat-{{ $json.session }}", "into": "reply"}, "after": "g"},
            {"id": "n", "type": "data.set", "name": "Say why not", "params": {"fields": [{"name": "reply", "value": "I can't take that message as it is: it holds {{ $json.guard.why }}. Please send it without that."}, {"name": "remember", "value": "{{ false }}"}], "keep": false}, "after": "g.blocked"}]})),
        ("when-it-fails", "Safety", "When any workflow fails, writes it to a log and shows you what went wrong.", json!({"name": "Tell me when something fails", "steps": [
            {"id": "t", "type": "trigger.error", "name": "A workflow failed", "params": {}},
            {"id": "w", "type": "file.write", "name": "Log it", "params": {"path": "~/Documents/joyflow-failures.log", "content": "{{ $now }} {{ $json.workflow }}: {{ $json.error }}\n", "how": "add to the end"}, "after": "t"},
            {"id": "n", "type": "sys.notify", "name": "Show me", "params": {"title": "{{ $json.workflow }} failed", "body": "{{ $json.error }}"}, "after": "w"}]})),
    ]
}

/// The gallery: id, name, group, what it does, how many steps.
pub fn list() -> Vec<Value> {
    all().into_iter().map(|(id, group, about, plan)| {
        // The apps it uses, so the gallery's search finds "Slack" or "Stripe".
        let mut uses: Vec<String> = plan["steps"].as_array().into_iter().flatten().filter_map(|s| s["params"]["app"].as_str().map(String::from)).collect();
        uses.dedup();
        json!({"id": id, "name": plan["name"], "group": group, "about": about, "steps": plan["steps"].as_array().map(|s| s.len()), "uses": uses})
    }).collect()
}

/// One template as a workflow, ready to save (switched off).
pub fn workflow(id: &str) -> Result<Value, String> {
    let (_, _, about, plan) = all().into_iter().find(|t| t.0 == id).ok_or("there is no such template")?;
    let (mut wf, _) = crate::build::assemble(&plan).map_err(|p| p.join("; "))?;
    wf["about"] = json!(about);
    Ok(wf)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_template_is_a_sound_workflow() {
        let _h = crate::test_home("templates");
        assert!(list().len() >= 100, "{}", list().len());
        let ids: std::collections::HashSet<String> = all().into_iter().map(|t| t.0).collect();
        assert_eq!(ids.len(), all().len(), "two templates share an id");
        for t in list() {
            let id = t["id"].as_str().unwrap();
            let plan = all().into_iter().find(|x| x.0 == id).unwrap().3;
            let (wf, notes) = crate::build::assemble(&plan).unwrap_or_else(|p| panic!("{id}: {p:?}"));
            assert!(notes.is_empty(), "{id}: {notes:?}");
            assert_eq!(wf["nodes"].as_array().unwrap().len(), plan["steps"].as_array().unwrap().len());
            // Every setting a template uses is one its step really has.
            for n in wf["nodes"].as_array().unwrap() {
                let kind = crate::nodes::kind(n["type"].as_str().unwrap()).unwrap();
                for (k, v) in n["params"].as_object().unwrap() {
                    let spec = kind.params.as_array().unwrap().iter().find(|p| p["name"] == k.as_str()).unwrap_or_else(|| panic!("{id}: {} has no setting '{k}'", kind.ty));
                    if let Some(options) = spec["options"].as_array() {
                        assert!(options.contains(v), "{id}: {} {k} can't be {v}", kind.ty);
                    }
                    // An app's action is one that app has, and its values are that action's.
                    if let Some(by) = spec["options_by"].as_object() {
                        let app = n["params"]["app"].as_str().unwrap();
                        assert!(by.get(app).and_then(|o| o.as_array()).is_some_and(|o| o.contains(v)), "{id}: {app} has no action {v}");
                    }
                    if let Some(by) = spec["defaults_by"].as_object() {
                        let key = format!("{}/{}", n["params"]["app"].as_str().unwrap(), n["params"]["op"].as_str().unwrap());
                        let known: Vec<&str> = by.get(&key).and_then(|d| d.as_array()).unwrap_or_else(|| panic!("{id}: no values known for {key}")).iter().filter_map(|d| d["name"].as_str()).collect();
                        for given in v.as_array().unwrap() {
                            assert!(known.contains(&given["name"].as_str().unwrap()), "{id}: {key} has no value {}", given["name"]);
                        }
                    }
                }
            }
            // It saves like a hand-made one.
            let saved = crate::store::save_workflow(workflow(id).unwrap()).unwrap_or_else(|e| panic!("{id}: {e}"));
            // And it runs from start to end, with every step that reaches outside stood in for.
            let mut tried = saved.clone();
            let r = crate::build::prove(&mut tried, &json!({"tests": [{"name": "dry", "data": {}}]}));
            assert_eq!(r["failed"], 0, "{id}: {}", r["results"][0]["why"]);
        }
    }
}
