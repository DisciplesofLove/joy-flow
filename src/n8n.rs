//! Brings in a workflow file exported from n8n. The file format is read, nothing of n8n's
//! code is used. Steps that have a match here are translated with their settings; the
//! rest arrive as "Do nothing" steps that keep their place and wiring, with a note saying
//! what they were, so the shape of the workflow is never lost.
use crate::expr::text;
use serde_json::{json, Value};

pub fn looks_like(v: &Value) -> bool {
    v["connections"].is_object() && v["nodes"].as_array().map(|n| n.iter().any(|x| x["type"].as_str().map(|t| t.contains("n8n-nodes") || t.contains('.')).unwrap_or(false) && x["parameters"].is_object())).unwrap_or(false)
}

/// n8n's `={{ ... }}` values in our form.
fn ex(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let s = s.strip_prefix('=').unwrap_or(s);
            json!(s.replace(".item.json", ".json").replace(".first().json", ".first").replace(".last().json", ".last").replace("$input.item.json", "$json").replace("$input.first().json", "$input.first").replace("$node[", "$node[").replace("].json[\"", "].json[\""))
        }
        Value::Array(a) => Value::Array(a.iter().map(ex).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), ex(x))).collect()),
        o => o.clone(),
    }
}

fn op(n8n: &str) -> &'static str {
    match n8n {
        "equals" | "equal" => "equals",
        "notEquals" | "notEqual" => "does not equal",
        "contains" => "contains",
        "notContains" => "does not contain",
        "startsWith" => "starts with",
        "endsWith" => "ends with",
        "gt" | "larger" | "after" => "is greater than",
        "lt" | "smaller" | "before" => "is less than",
        "gte" | "largerEqual" => "is at least",
        "lte" | "smallerEqual" => "is at most",
        "empty" | "isEmpty" | "notExists" => "is empty",
        "notEmpty" | "isNotEmpty" | "exists" => "is not empty",
        "true" => "is true",
        "false" => "is false",
        _ => "equals",
    }
}

/// The first condition of an If or Filter, and how many there were.
fn condition(p: &Value) -> (Value, usize) {
    if let Some(list) = p["conditions"]["conditions"].as_array() {
        let c = list.first().cloned().unwrap_or(Value::Null);
        return (json!({"left": ex(&c["leftValue"]), "op": op(c["operator"]["operation"].as_str().unwrap_or("equals")), "right": ex(&c["rightValue"])}), list.len());
    }
    let mut all = Vec::new();
    for kind in ["string", "number", "boolean", "dateTime"] {
        for c in p["conditions"][kind].as_array().into_iter().flatten() {
            all.push(json!({"left": ex(&c["value1"]), "op": op(c["operation"].as_str().unwrap_or("equal")), "right": ex(&c["value2"])}));
        }
    }
    let n = all.len();
    (all.into_iter().next().unwrap_or_else(|| json!({"left": "", "op": "is true", "right": ""})), n)
}

fn pairs(v: &Value) -> Value {
    Value::Object(v.as_array().into_iter().flatten().filter(|p| !text(&p["name"]).is_empty()).map(|p| (text(&p["name"]), ex(&p["value"]))).collect())
}


/// n8n's app steps and app starts that have a ready-made app here:
/// (n8n step, our app, our action, [(our detail, n8n setting)]). A step named `x#list`
/// is used when the n8n step was reading (get, get all, search) instead of writing; one
/// ending in `Trigger` becomes "When an app has something new".
const SERVICES: &[(&str, &str, &str, &[(&str, &str)])] = &[
    ("gmail", "Gmail", "Send an email", &[("to", "sendTo"), ("subject", "subject"), ("text", "message")]),
    ("gmail#list", "Gmail", "List messages", &[("search", "filters.q")]),
    ("googleSheets", "Google Sheets", "Add a row", &[("spreadsheet_id", "documentId"), ("range", "sheetName")]),
    ("googleSheets#list", "Google Sheets", "Read rows", &[("spreadsheet_id", "documentId"), ("range", "sheetName")]),
    ("googleCalendar", "Google Calendar", "Add an event", &[("calendar_id", "calendar"), ("title", "additionalFields.summary"), ("start", "start"), ("end", "end")]),
    ("googleCalendar#list", "Google Calendar", "List coming events", &[("calendar_id", "calendar")]),
    ("googleDrive", "Google Drive", "List files", &[("search", "queryString")]),
    ("googleDocs", "Google Docs", "Add text at the end", &[("document_id", "documentURL")]),
    ("googleTasks", "Google Tasks", "Add a task", &[("tasklist", "task"), ("title", "title")]),
    ("googleTasks#list", "Google Tasks", "List tasks", &[("tasklist", "task")]),
    ("googleContacts", "Google Contacts", "Add a contact", &[("name", "givenName")]),
    ("googleContacts#list", "Google Contacts", "List contacts", &[]),
    ("googleTranslate", "Google Translate", "Translate text", &[("text", "text"), ("to", "translateTo")]),
    ("googleChat", "Google Chat", "Send a message (webhook)", &[("text", "messageUi.text")]),
    ("googleAnalytics", "Google Analytics", "Run a report", &[("property_id", "propertyId")]),
    ("notion", "Notion", "Add a page to a database", &[("database_id", "databaseId"), ("title", "title")]),
    ("notion#list", "Notion", "List a database's pages", &[("database_id", "databaseId")]),
    ("airtable", "Airtable", "Add a record", &[("base_id", "base"), ("table", "table")]),
    ("airtable#list", "Airtable", "List records", &[("base_id", "base"), ("table", "table")]),
    ("todoist", "Todoist", "Add a task", &[("task", "content")]),
    ("trello", "Trello", "Add a card", &[("list_id", "listId"), ("name", "name"), ("details", "description")]),
    ("github", "GitHub", "Create an issue", &[("owner", "owner"), ("repo", "repository"), ("title", "title"), ("body", "body")]),
    ("github#list", "GitHub", "List open issues", &[("owner", "owner"), ("repo", "repository")]),
    ("gitlab", "GitLab", "Make an issue", &[("project", "repository"), ("title", "title"), ("details", "body")]),
    ("gitlab#list", "GitLab", "List open issues", &[("project", "repository")]),
    ("bitbucket", "Bitbucket", "Create an issue", &[("workspace", "workspace"), ("repo", "repository"), ("title", "title")]),
    ("jira", "Jira", "Make an issue", &[("project", "project"), ("summary", "summary"), ("details", "additionalFields.description")]),
    ("jira#list", "Jira", "Find issues (JQL)", &[("jql", "options.jql")]),
    ("asana", "Asana", "Add a task", &[("name", "name"), ("notes", "otherProperties.notes")]),
    ("clickUp", "ClickUp", "Add a task", &[("list_id", "list"), ("name", "name")]),
    ("linear", "Linear", "Make an issue", &[("team_id", "teamId"), ("title", "title"), ("details", "additionalFields.description")]),
    ("mondayCom", "monday.com", "Add an item", &[("board_id", "boardId"), ("name", "name")]),
    ("wrike", "Wrike", "Add a task", &[("title", "title")]),
    ("hubspot", "HubSpot", "Add a contact", &[("email", "email")]),
    ("hubspot#list", "HubSpot", "List contacts", &[]),
    ("pipedrive", "Pipedrive", "Add a person", &[("name", "name")]),
    ("salesforce", "Salesforce", "Add a lead", &[("last_name", "lastname"), ("company", "company")]),
    ("zendesk", "Zendesk", "Open a ticket", &[("text", "description")]),
    ("zendesk#list", "Zendesk", "List open tickets", &[]),
    ("freshdesk", "Freshdesk", "Open a ticket", &[("email", "requesterIdentificationValue"), ("subject", "options.subject")]),
    ("freshdesk#list", "Freshdesk", "List tickets", &[]),
    ("intercom", "Intercom", "Add a contact", &[("email", "email")]),
    ("helpScout#list", "Help Scout", "List active conversations", &[]),
    ("mailchimp", "Mailchimp", "Add a subscriber", &[("list_id", "list"), ("email", "email"), ("status", "status")]),
    ("sendGrid", "SendGrid", "Send an email", &[("to", "toEmail"), ("from", "fromEmail"), ("subject", "subject"), ("text", "contentValue")]),
    ("mailgun", "Mailgun", "Send an email", &[("from", "fromEmail"), ("to", "toEmail"), ("subject", "subject"), ("text", "text")]),
    ("sendInBlue", "Brevo", "Send an email", &[("from", "sender"), ("to", "receipients"), ("subject", "subject"), ("text", "textContent")]),
    ("brevo", "Brevo", "Send an email", &[("from", "sender"), ("to", "receipients"), ("subject", "subject"), ("text", "textContent")]),
    ("mailjet", "Mailjet", "Send an email", &[("from", "fromEmail"), ("to", "toEmail"), ("subject", "subject"), ("text", "text")]),
    ("convertKit", "Kit (ConvertKit)", "Add a subscriber", &[("email", "email")]),
    ("activeCampaign", "ActiveCampaign", "Add or update a contact", &[("email", "email")]),
    ("activeCampaign#list", "ActiveCampaign", "List contacts", &[]),
    ("mailerLite", "MailerLite", "Add a subscriber", &[("email", "email")]),
    ("mailerLite#list", "MailerLite", "List subscribers", &[]),
    ("twilio", "Twilio (SMS)", "Send a text", &[("to", "to"), ("from", "from"), ("text", "message")]),
    ("plivo", "Plivo", "Send a text", &[("to", "to"), ("from", "from"), ("text", "message")]),
    ("whatsApp", "WhatsApp (Cloud API)", "Send a text", &[("phone_number_id", "phoneNumberId"), ("to", "recipientPhoneNumber"), ("text", "textBody")]),
    ("matrix", "Matrix", "Send a message", &[("room_id", "roomId"), ("text", "text")]),
    ("mattermost", "Mattermost", "Post a message", &[("channel_id", "channelId"), ("text", "message")]),
    ("rocketchat", "Rocket.Chat", "Post a message", &[("channel", "channel"), ("text", "text")]),
    ("zulip", "Zulip", "Send a stream message", &[("stream", "stream"), ("topic", "topic"), ("text", "content")]),
    ("ciscoWebex", "Webex", "Send a message", &[("room_id", "roomId"), ("text", "text")]),
    ("line", "LINE", "Push a message", &[("text", "message")]),
    ("microsoftTeams", "Microsoft Teams (signed in)", "Post in a channel", &[("team_id", "teamId"), ("channel_id", "channelId"), ("text", "message")]),
    ("microsoftOutlook", "Microsoft Outlook", "Send an email", &[("to", "toRecipients"), ("subject", "subject"), ("text", "bodyContent")]),
    ("microsoftOutlook#list", "Microsoft Outlook", "List unread emails", &[]),
    ("microsoftOneDrive", "Microsoft OneDrive", "List files in a folder", &[]),
    ("microsoftExcel", "Microsoft Excel", "Add a row to a table", &[("file_id", "workbook"), ("table", "table")]),
    ("microsoftExcel#list", "Microsoft Excel", "Read a table's rows", &[("file_id", "workbook"), ("table", "table")]),
    ("microsoftToDo", "Microsoft To Do", "Add a task", &[("list_id", "taskListId"), ("title", "title")]),
    ("microsoftToDo#list", "Microsoft To Do", "List tasks", &[("list_id", "taskListId")]),
    ("pushover", "Pushover", "Send a notification", &[("user_key", "userKey"), ("text", "message")]),
    ("pushbullet", "Pushbullet", "Send a note", &[("title", "title"), ("text", "body")]),
    ("gotify", "Gotify", "Send a notification", &[("text", "message"), ("title", "additionalFields.title")]),
    ("twitter", "X (Twitter)", "Post", &[("text", "text")]),
    ("linkedIn", "LinkedIn", "Post as yourself", &[("person_id", "person"), ("text", "text")]),
    ("wordpress", "WordPress", "Write a post (draft)", &[("title", "title"), ("content", "additionalFields.content")]),
    ("discourse", "Discourse", "Create a topic", &[("title", "title"), ("text", "content")]),
    ("webflow", "Webflow", "Add a collection item", &[("collection_id", "collectionId")]),
    ("webflow#list", "Webflow", "List collection items", &[("collection_id", "collectionId")]),
    ("contentful#list", "Contentful", "List entries", &[("space_id", "spaceId")]),
    ("strapi", "Strapi", "Add an entry", &[("collection", "contentType")]),
    ("strapi#list", "Strapi", "List entries", &[("collection", "contentType")]),
    ("coda", "Coda", "Add a row", &[("doc_id", "docId"), ("table_id", "tableId")]),
    ("coda#list", "Coda", "List a table's rows", &[("doc_id", "docId"), ("table_id", "tableId")]),
    ("shopify#list", "Shopify", "List recent orders", &[]),
    ("wooCommerce#list", "WooCommerce", "List recent orders", &[]),
    ("stripe#list", "Stripe", "List recent payments", &[]),
    ("quickbooks", "QuickBooks Online", "Add a customer", &[("name", "displayName")]),
    ("xero", "Xero", "Add a contact", &[("name", "name")]),
    ("xero#list", "Xero", "List invoices", &[]),
    ("dropbox#list", "Dropbox", "List a folder", &[("folder", "path")]),
    ("box#list", "Box", "List a folder", &[("folder_id", "folderId")]),
    ("zoom", "Zoom", "Make a meeting", &[("topic", "topic")]),
    ("bitly", "Bitly", "Shorten a link", &[("url", "longUrl")]),
    ("supabase", "Supabase", "Add a row", &[("table", "tableId")]),
    ("supabase#list", "Supabase", "Read rows", &[("table", "tableId")]),
    ("baserow", "Baserow", "Add a row", &[("table_id", "tableId")]),
    ("baserow#list", "Baserow", "List rows", &[("table_id", "tableId")]),
    ("nocoDb", "NocoDB", "Add a record", &[("table_id", "table")]),
    ("nocoDb#list", "NocoDB", "List records", &[("table_id", "table")]),
    ("elasticsearch", "Elasticsearch", "Add a document", &[("index", "indexId")]),
    ("elasticsearch#list", "Elasticsearch", "Search", &[("index", "indexId")]),
    ("homeAssistant", "Home Assistant", "Call a service", &[("domain", "domain"), ("service", "service")]),
    ("openWeatherMap", "OpenWeatherMap", "Weather now in a city", &[("city", "cityName")]),
    ("hackerNews#list", "Hacker News", "Front page", &[]),
    ("deepL", "DeepL", "Translate text", &[("text", "text"), ("to", "translateTo")]),
    ("sentryIo#list", "Sentry", "List a project's open issues", &[("organization", "organizationSlug"), ("project", "projectSlug")]),
    ("pagerDuty#list", "PagerDuty", "List open incidents", &[]),
    ("segment", "Segment", "Track an event", &[("user_id", "userId"), ("event", "event")]),
    ("postHog", "PostHog", "Capture an event", &[("who", "distinctId"), ("event", "eventName")]),
    ("clockify", "Clockify", "Add a time entry", &[("workspace_id", "workspaceId"), ("description", "additionalFields.description")]),
    ("harvest#list", "Harvest", "List time entries", &[]),
    ("spotify#list", "Spotify", "List recently played", &[]),
    ("strava#list", "Strava", "List my activities", &[]),
    ("raindrop", "Raindrop.io", "Save a link", &[("link", "link"), ("title", "additionalFields.title")]),
    ("raindrop#list", "Raindrop.io", "List saved links", &[]),
    ("perplexity", "Perplexity", "Ask with web search", &[("model", "model")]),
    ("hunter", "Hunter", "Find an email", &[("domain", "domain"), ("first_name", "firstname"), ("last_name", "lastname")]),
    ("lemlist", "lemlist", "Add a lead to a campaign", &[("campaign_id", "campaignId"), ("email", "email")]),
    // Starts: n8n waited for the app to call; here Joy Flow looks at the app's list.
    ("gmailTrigger", "Gmail", "List messages", &[("search", "filters.q")]),
    ("googleSheetsTrigger", "Google Sheets", "Read rows", &[("spreadsheet_id", "documentId"), ("range", "sheetName")]),
    ("googleCalendarTrigger", "Google Calendar", "List coming events", &[("calendar_id", "calendarId")]),
    ("googleDriveTrigger", "Google Drive", "List files", &[]),
    ("githubTrigger", "GitHub", "List open issues", &[("owner", "owner"), ("repo", "repository")]),
    ("gitlabTrigger", "GitLab", "List open issues", &[("project", "repository")]),
    ("airtableTrigger", "Airtable", "List records", &[("base_id", "baseId"), ("table", "tableId")]),
    ("notionTrigger", "Notion", "List a database's pages", &[("database_id", "databaseId")]),
    ("hubspotTrigger", "HubSpot", "List contacts", &[]),
    ("shopifyTrigger", "Shopify", "List recent orders", &[]),
    ("wooCommerceTrigger", "WooCommerce", "List recent orders", &[]),
    ("stripeTrigger", "Stripe", "List recent payments", &[]),
    ("typeformTrigger", "Typeform", "List responses", &[("form_id", "formId")]),
    ("calendlyTrigger", "Calendly", "List coming meetings", &[]),
    ("jotFormTrigger", "Jotform", "List a form's submissions", &[("form_id", "form")]),
    ("eventbriteTrigger", "Eventbrite", "List my events", &[("organization_id", "organization")]),
    ("surveyMonkeyTrigger", "SurveyMonkey", "List a survey's answers", &[("survey_id", "surveyIds")]),
    ("microsoftOutlookTrigger", "Microsoft Outlook", "List unread emails", &[]),
    ("microsoftOneDriveTrigger", "Microsoft OneDrive", "List files in a folder", &[]),
    ("zendeskTrigger", "Zendesk", "List open tickets", &[]),
    ("jiraTrigger", "Jira", "Find issues (JQL)", &[]),
    ("helpScoutTrigger", "Help Scout", "List active conversations", &[]),
    ("activeCampaignTrigger", "ActiveCampaign", "List contacts", &[]),
    ("convertKitTrigger", "Kit (ConvertKit)", "List subscribers", &[]),
    ("mailerLiteTrigger", "MailerLite", "List subscribers", &[]),
    ("webflowTrigger", "Webflow", "List collection items", &[]),
    ("stravaTrigger", "Strava", "List my activities", &[]),
    ("togglTrigger", "Toggl Track", "List my time entries", &[]),
    ("calTrigger", "Cal.com", "List bookings", &[]),
    ("acuitySchedulingTrigger", "Acuity Scheduling", "List appointments", &[]),
    ("clockifyTrigger", "Clockify", "List a user's time entries", &[("workspace_id", "workspaceId")]),
    ("figmaTrigger", "Figma", "List a file's comments", &[]),
];

/// An n8n setting by a dotted path; n8n's pick-from-a-list values keep theirs in `value`.
fn setting(p: &Value, path: &str) -> Value {
    let mut v = p;
    for part in path.split('.') {
        v = &v[part];
    }
    let v = if v["value"].is_null() || !v.is_object() { v } else { &v["value"] };
    match v {
        Value::Null => Value::Null,
        Value::String(_) | Value::Number(_) | Value::Bool(_) => ex(v),
        o => json!(o.to_string()),
    }
}

/// An n8n app step (or app start) as "Use an app" (or "When an app has something new").
fn service(ty: &str, p: &Value) -> Option<(&'static str, Value, String)> {
    let reads = matches!(p["operation"].as_str().unwrap_or(""), "get" | "getAll" | "getMany" | "read" | "search" | "list" | "lookup");
    let start = ty.ends_with("Trigger");
    let find = |name: &str| SERVICES.iter().find(|s| s.0 == name);
    let (wrote, read) = (find(ty), find(&format!("{ty}#list")));
    let (_, app, action, details) = *if start { wrote? } else if reads { read.or(wrote)? } else { wrote.or(read)? };
    let values: Vec<Value> = details.iter().map(|(ours, theirs)| (ours, setting(p, theirs))).filter(|(_, v)| !v.is_null()).map(|(ours, v)| json!({"name": ours, "value": v})).collect();
    let did = [text(&p["resource"]), text(&p["operation"])].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" / ");
    if start {
        let events = if p["events"].is_null() { text(&p["event"]) } else { p["events"].to_string() };
        return Some(("trigger.app", json!({"app": app, "op": action, "values": values}), format!("In n8n this waited for {app} to call{}. Here it looks at '{action}' every few minutes and starts once for each new entry. Check its details and pick a connection.", if events.is_empty() { String::new() } else { format!(" ({events})") })));
    }
    Some(("app.call", json!({"app": app, "op": action, "values": values}), format!("n8n's {ty} step{} came across as {app}: {action}. Check its details and pick a connection.", if did.is_empty() { String::new() } else { format!(" ({did})") })))
}

/// One n8n step as (our type, our settings, a remark for the person or "").
fn step(ty: &str, version: f64, p: &Value) -> (&'static str, Value, String) {
    let s = |k: &str| ex(&p[k]);
    let none = String::new();
    match ty {
        "manualTrigger" | "start" => ("trigger.manual", json!({}), none),
        // In Joy Flow every workflow is already an MCP tool (`joyflow mcp`), so n8n's MCP trigger becomes a plain start.
        "mcpTrigger" => ("trigger.manual", json!({}), "n8n's MCP server trigger: in Joy Flow every workflow is already an MCP tool (joyflow mcp), so this one starts by hand or when an assistant runs it.".into()),
        "scheduleTrigger" => {
            let r = &p["rule"]["interval"][0];
            let at = format!("{:02}:{:02}", r["triggerAtHour"].as_u64().unwrap_or(0), r["triggerAtMinute"].as_u64().unwrap_or(0));
            let params = match r["field"].as_str().unwrap_or("days") {
                "seconds" => json!({"mode": "every", "every": r["secondsInterval"].as_u64().unwrap_or(30), "unit": "seconds"}),
                "minutes" => json!({"mode": "every", "every": r["minutesInterval"].as_u64().unwrap_or(5), "unit": "minutes"}),
                "hours" => json!({"mode": "every", "every": r["hoursInterval"].as_u64().unwrap_or(1), "unit": "hours"}),
                "weeks" => {
                    let names = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
                    let days: Vec<&str> = r["triggerAtDay"].as_array().into_iter().flatten().filter_map(|d| d.as_u64()).map(|d| names[(d % 7) as usize]).collect();
                    json!({"mode": "weekly", "time": at, "days": if days.is_empty() { "mon".to_string() } else { days.join(",") }})
                }
                "cronExpression" => json!({"mode": "cron", "cron": text(&r["expression"]).split_whitespace().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ")}),
                _ => json!({"mode": "daily", "time": at}),
            };
            ("trigger.schedule", params, none)
        }
        "cron" => {
            let t = &p["triggerTimes"]["item"][0];
            let params = match t["mode"].as_str().unwrap_or("everyDay") {
                "everyMinute" => json!({"mode": "every", "every": 1, "unit": "minutes"}),
                "everyHour" => json!({"mode": "every", "every": 1, "unit": "hours"}),
                "custom" => json!({"mode": "cron", "cron": text(&t["cronExpression"]).split_whitespace().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ")}),
                _ => json!({"mode": "daily", "time": format!("{:02}:{:02}", t["hour"].as_u64().unwrap_or(9), t["minute"].as_u64().unwrap_or(0))}),
            };
            ("trigger.schedule", params, "Check the schedule: older n8n schedules don't all translate.".into())
        }
        "webhook" => ("trigger.webhook", json!({"path": text(&p["path"]), "method": match p["httpMethod"].as_str().unwrap_or("GET") { m @ ("GET" | "POST" | "PUT" | "DELETE") => m, _ => "any" }, "respond": if p["responseMode"].as_str().unwrap_or("onReceived") == "onReceived" { "at once" } else { "when finished" }}), none),
        "formTrigger" => ("trigger.form", json!({"path": text(&p["path"]), "title": text(&p["formTitle"]), "intro": text(&p["formDescription"]), "fields": p["formFields"]["values"].as_array().into_iter().flatten().map(|f| { let l = text(&f["fieldLabel"]); format!("{}: {l}{}", l.to_lowercase().replace(' ', "_"), if f["requiredField"] == true { " *" } else { "" }) }).collect::<Vec<_>>().join("\n")}), none),
        "errorTrigger" => ("trigger.error", json!({}), none),
        "executeWorkflowTrigger" => ("trigger.flow", json!({}), none),
        "httpRequest" => {
            let body = if p["jsonBody"].is_string() { ex(&p["jsonBody"]) } else if p["bodyParameters"]["parameters"].is_array() { pairs(&p["bodyParameters"]["parameters"]) } else if p["bodyParametersUi"]["parameter"].is_array() { pairs(&p["bodyParametersUi"]["parameter"]) } else { json!("") };
            let remark = if p["authentication"].as_str().map(|a| a != "none").unwrap_or(false) { "This web request signed in with an n8n credential: pick a connection for it.".to_string() } else { none };
            ("http.request", json!({"method": p["method"].as_str().or(p["requestMethod"].as_str()).unwrap_or("GET"), "url": s("url"), "query": pairs(&p["queryParameters"]["parameters"]), "headers": pairs(&p["headerParameters"]["parameters"]), "body": body,
                // n8n hands on the answer's body as the item unless "full response" is on.
                "give": if p["options"]["response"]["response"]["fullResponse"] == true || p["options"]["fullResponse"] == true { "the whole answer" } else { "just the body" }}), remark)
        }
        "if" | "filter" => {
            let (c, n) = condition(p);
            (if ty == "if" { "logic.if" } else { "data.filter" }, c, if n > 1 { format!("n8n had {n} conditions here; only the first came across. Add the others with more If steps or one expression.") } else { none })
        }
        "switch" => {
            let mut out = json!({});
            let rules: Vec<Value> = p["rules"]["values"].as_array().or(p["rules"]["rules"].as_array()).cloned().unwrap_or_default();
            out["value"] = match rules.first().map(|r| &r["conditions"]["conditions"][0]["leftValue"]) {
                Some(v) if !v.is_null() => ex(v),
                _ => s("value1"),
            };
            for (i, r) in rules.iter().take(4).enumerate() {
                let v = if r["conditions"]["conditions"][0]["rightValue"].is_null() { ex(&r["value2"]) } else { ex(&r["conditions"]["conditions"][0]["rightValue"]) };
                out[format!("case{}", i + 1)] = v;
            }
            ("logic.switch", out, if rules.len() > 4 { "n8n had more than 4 paths; only 4 came across.".into() } else { none })
        }
        "set" => {
            let mut fields = Vec::new();
            for a in p["assignments"]["assignments"].as_array().into_iter().flatten() {
                fields.push(json!({"name": a["name"], "value": ex(&a["value"])}));
            }
            for a in p["fields"]["values"].as_array().into_iter().flatten() {
                let v = ["stringValue", "numberValue", "booleanValue", "arrayValue", "objectValue"].iter().map(|k| &a[*k]).find(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                fields.push(json!({"name": a["name"], "value": ex(&v)}));
            }
            for kind in ["string", "number", "boolean"] {
                for a in p["values"][kind].as_array().into_iter().flatten() {
                    fields.push(json!({"name": a["name"], "value": ex(&a["value"])}));
                }
            }
            let keep = !(p["keepOnlySet"] == true || p["include"] == "none" || p["includeOtherFields"] == false);
            ("data.set", json!({"fields": fields, "keep": keep}), none)
        }
        "code" if p["language"] == "python" || p["language"] == "pythonNative" => ("code.python", json!({"code": text(&p["pythonCode"]), "mode": if p["mode"] == "runOnceForEachItem" { "once per item" } else { "once for all items" }}), "This was Python code in n8n and is a Python step here. n8n's own names (_input, _json, item.json) are not there: use items and item, which are plain dicts.".into()),
        "code" => ("code.js", json!({"code": text(&p["jsCode"]), "mode": if p["mode"] == "runOnceForEachItem" { "once per item" } else { "once for all items" }}), none),
        "function" => ("code.js", json!({"code": text(&p["functionCode"]), "mode": "once for all items"}), none),
        "functionItem" => ("code.js", json!({"code": text(&p["functionCode"]), "mode": "once per item"}), none),
        "merge" => ("logic.merge", json!({"how": match p["mode"].as_str().unwrap_or("append") { "combine" | "mergeByIndex" if p["combineBy"].as_str().unwrap_or("combineByPosition") != "combineByFields" => "pair up by position", "combine" | "mergeByKey" => "pair up by a field", "chooseBranch" | "passThrough" => "wait, then pass A on", _ => "one after the other" }, "field": text(&p["fieldsToMatchString"])}), none),
        "splitInBatches" => ("logic.loop", json!({"size": p["batchSize"].as_u64().unwrap_or(1)}), none),
        "wait" => ("logic.wait", json!({"seconds": p["amount"].as_f64().unwrap_or(1.0), "unit": p["unit"].as_str().unwrap_or("seconds")}), if p["resume"].as_str().map(|r| r != "timeInterval").unwrap_or(false) { "n8n waited for something other than time here; in Joy Flow use 'Wait for approval' or a webhook.".into() } else { none }),
        "noOp" => ("logic.noop", json!({}), none),
        "stickyNote" => ("note", json!({"text": text(&p["content"])}), none),
        "limit" => ("data.limit", json!({"count": p["maxItems"].as_u64().unwrap_or(1), "from": if p["keep"] == "lastItems" { "the end" } else { "the start" }}), none),
        "sort" => ("data.sort", json!({"field": text(&p["sortFieldsUi"]["sortField"][0]["fieldName"]), "order": if p["sortFieldsUi"]["sortField"][0]["order"] == "descending" { "largest first" } else { "smallest first" }}), none),
        "removeDuplicates" => ("data.dedupe", json!({"field": text(&p["fieldsToCompare"]).split(',').next().unwrap_or("").trim()}), none),
        "splitOut" => ("data.split", json!({"field": text(&p["fieldToSplitOut"])}), none),
        "aggregate" => ("data.aggregate", json!({"into": "items"}), none),
        "executeWorkflow" => ("flow.run", json!({"workflow": text(&p["workflowId"]["cachedResultName"])}), "Pick which workflow this step runs.".into()),
        "respondToWebhook" => ("flow.respond", json!({"status": p["options"]["responseCode"].as_u64().unwrap_or(200), "body": if p["responseBody"].is_null() { json!("{{ $json }}") } else { s("responseBody") }}), none),
        "stopAndError" => ("logic.stop", json!({"message": s("errorMessage")}), none),
        "readBinaryFile" | "readBinaryFiles" => ("file.read", json!({"path": if p["filePath"].is_null() { s("fileSelector") } else { s("filePath") }}), none),
        "writeBinaryFile" => ("file.write", json!({"path": s("fileName"), "content": "{{ $json.data }}"}), none),
        "readWriteFile" => if p["operation"] == "write" { ("file.write", json!({"path": s("fileName"), "content": "{{ $json.data }}"}), none) } else { ("file.read", json!({"path": s("fileSelector")}), none) },
        "executeCommand" => ("sys.command", json!({"program": "/bin/sh", "args": ["-c", text(&ex(&p["command"]))]}), none),
        "emailSend" => ("email.send", json!({"to": s("toEmail"), "subject": s("subject"), "body": if p["text"].is_null() { if p["html"].is_null() { s("message") } else { s("html") } } else { s("text") }, "html": p["text"].is_null() && !p["html"].is_null()}), "Pick an email connection for this step.".into()),
        "emailReadImap" => ("email.read", json!({"folder": if p["mailbox"].is_null() { json!("INBOX") } else { s("mailbox") }, "which": "new since the last look"}), "n8n started the workflow when mail came in; here, put a schedule in front of this step, or use the 'When an email arrives' start. Pick an email connection.".into()),
        "rssFeedRead" => ("rss.read", json!({"url": s("url"), "only_new": false}), none),
        "postgres" => ("db.postgres", json!({"query": s("query"), "values": []}), "Pick a database connection for this step.".into()),
        "slack" => ("app.call", json!({"app": "Slack", "op": "Send a message", "values": [{"name": "channel", "value": if p["channelId"]["value"].is_null() { s("channel") } else { ex(&p["channelId"]["value"]) }}, {"name": "text", "value": s("text")}]}), "Pick a connection with your Slack bot token.".into()),
        "telegram" => ("app.call", json!({"app": "Telegram", "op": "Send a message", "values": [{"name": "chat_id", "value": s("chatId")}, {"name": "text", "value": s("text")}]}), "Pick a connection with your Telegram bot token.".into()),
        "discord" => ("app.call", json!({"app": "Discord", "op": "Send a message (webhook)", "values": [{"name": "webhook_url", "value": ""}, {"name": "text", "value": if p["content"].is_null() { s("text") } else { s("content") }}]}), "Fill in the Discord webhook address.".into()),
        "openAi" | "lmChatOpenAi" | "chainLlm" | "agent" => (if ty == "agent" { "ai.agent" } else { "ai.ask" }, if ty == "agent" { json!({"task": if p["text"].is_null() { json!("{{ $json.chatInput }}") } else { s("text") }}) } else { json!({"prompt": if p["text"].is_null() { if p["prompt"].is_null() { json!("{{ $json.text }}") } else { s("prompt") } } else { s("text") }}) }, "This AI step now uses the model on this computer; pick an AI connection if it should use another.".into()),
        // The older all-in-one list step.
        "itemLists" => match p["operation"].as_str().unwrap_or("splitOutItems") {
            "limit" => ("data.limit", json!({"count": p["maxItems"].as_u64().unwrap_or(1)}), none),
            "sort" => ("data.sort", json!({"field": text(&p["sortFieldsUi"]["sortField"][0]["fieldName"]), "order": if p["sortFieldsUi"]["sortField"][0]["order"] == "descending" { "largest first" } else { "smallest first" }}), none),
            "removeDuplicates" => ("data.dedupe", json!({"field": text(&p["fieldsToCompare"]["fields"][0]["fieldName"])}), none),
            "aggregateItems" | "concatenateItems" => ("data.aggregate", json!({"into": "items"}), none),
            _ => ("data.split", json!({"field": text(&p["fieldToSplitOut"])}), none),
        },
        "rssFeedReadTrigger" => ("trigger.rss", json!({"url": s("feedUrl")}), none),
        "localFileTrigger" => ("trigger.files", json!({"folder": if p["path"].is_null() { s("folder") } else { s("path") }}), "Check the folder: n8n may have watched one file, Joy Flow watches a folder.".into()),
        "chatTrigger" | "manualChatTrigger" => ("trigger.manual", json!({"data": {"chatInput": "Hello"}}), "n8n's chat start: here it starts by hand with a sample message in chatInput, or from a web address or form you put in front.".into()),
        "n8nTrigger" | "workflowTrigger" => ("trigger.start", json!({}), "In n8n this started when n8n or the workflow was switched on; here it starts when Joy Flow starts.".into()),
        "executionData" => ("logic.noop", json!({}), none),
        other if service(other, p).is_some() => service(other, p).unwrap(),
        _ => ("logic.noop", json!({}), format!("n8n's '{ty}' step (version {version}) has no match in Joy Flow yet. It passes items through unchanged. Its n8n settings: {}", p.to_string().chars().take(600).collect::<String>())),
    }
}

/// Turns an n8n export into a Joy Flow workflow. Returns the workflow and remarks.
/// n8n's chat model steps (Ollama, OpenAI, Anthropic and the rest) hang under an AI step
/// through an `ai_languageModel` line. In Joy Flow the AI step names its own model, so the
/// model step is folded into it. Returns: model step name -> (AI step it serves, model, provider).
fn language_models(n: &Value) -> std::collections::HashMap<String, (String, String, String)> {
    let mut out = std::collections::HashMap::new();
    let types: std::collections::HashMap<String, (String, Value)> = n["nodes"].as_array().into_iter().flatten()
        .map(|x| (text(&x["name"]), (text(&x["type"]).rsplit('.').next().unwrap_or("").to_string(), x["parameters"].clone())))
        .collect();
    for (from, outs) in n["connections"].as_object().into_iter().flatten() {
        let Some(target) = outs["ai_languageModel"].as_array().and_then(|a| a.first()).and_then(|a| a.as_array()).and_then(|a| a.first()) else { continue };
        let Some((ty, p)) = types.get(from) else { continue };
        let model = if p["model"].is_object() { text(&p["model"]["value"]) } else { text(&p["model"]) };
        let model = if model.is_empty() { text(&p["modelName"]) } else { model };
        let provider = ty.trim_start_matches("lmChat").trim_start_matches("lm").to_string();
        out.insert(from.clone(), (text(&target["node"]), model, provider));
    }
    out
}

pub fn convert(n: &Value) -> Result<(Value, Vec<String>), String> {
    let list = n["nodes"].as_array().ok_or("this n8n file has no steps")?;
    let (mut nodes, mut remarks, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let mut ids = std::collections::HashMap::new();
    let mut loops_new = std::collections::HashSet::new();
    let models = language_models(n);
    let mut model_for: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
    for (target, model, provider) in models.values() {
        model_for.insert(target.clone(), (model.clone(), provider.clone()));
    }
    for (i, x) in list.iter().enumerate() {
        let full = text(&x["type"]);
        let ty = full.rsplit('.').next().unwrap_or(&full).to_string();
        let version = x["typeVersion"].as_f64().unwrap_or(1.0);
        let name = text(&x["name"]);
        // A chat model step that only feeds an AI step: folded into that step below.
        if models.contains_key(&name) {
            continue;
        }
        let (kind, mut params, mut remark) = step(&ty, version, &x["parameters"]);
        if let Some((model, provider)) = model_for.get(&name) {
            if kind.starts_with("ai.") && !model.is_empty() {
                params["model"] = json!(model);
            }
            remark = if provider.eq_ignore_ascii_case("ollama") {
                format!("In n8n this used Ollama's {model}. It now asks the AI on this computer with that model name; to use Ollama itself, pick an AI connection pointed at http://127.0.0.1:11434/v1.")
            } else {
                format!("In n8n this used {provider} ({model}). Pick an AI connection for {provider} so it keeps using it; until then it asks the AI on this computer.")
            };
        }
        let id = format!("n{}", i + 1);
        if ty == "splitInBatches" && version >= 3.0 {
            loops_new.insert(name.clone());
        }
        let pos = json!([x["position"][0].as_f64().unwrap_or(i as f64 * 260.0).round(), x["position"][1].as_f64().unwrap_or(160.0).round()]);
        if !remark.is_empty() {
            remarks.push(format!("{name}: {remark}"));
            if kind == "logic.noop" {
                notes.push(json!({"id": format!("note{}", i + 1), "type": "note", "name": format!("About {name}"), "params": {"text": remark}, "pos": [pos[0], pos[1].as_f64().unwrap_or(0.0) + 90.0]}));
            }
        }
        let mut node = json!({"id": id, "type": kind, "name": name, "params": params, "pos": pos});
        if x["disabled"] == true {
            node["disabled"] = json!(true);
        }
        if x["continueOnFail"] == true || x["onError"] == "continueRegularOutput" {
            node["on_error"] = json!("continue");
        }
        if x["retryOnFail"] == true {
            node["retry"] = json!({"times": x["maxTries"].as_u64().unwrap_or(3).saturating_sub(1), "wait_ms": x["waitBetweenTries"].as_u64().unwrap_or(1000)});
        }
        ids.insert(name, (id, kind));
        nodes.push(node);
    }
    let mut edges = Vec::new();
    for (from, outs) in n["connections"].as_object().into_iter().flatten() {
        let Some((fid, fkind)) = ids.get(from) else { continue };
        let kind = crate::nodes::kind(fkind).ok_or("unknown step")?;
        for (index, targets) in outs["main"].as_array().into_iter().flatten().enumerate() {
            // n8n's newer Loop puts "done" first and "loop" second; ours is the other way round.
            let index = if loops_new.contains(from) { 1 - index.min(1) } else { index };
            let Some(out) = kind.outputs.get(index).or(kind.outputs.last()) else { continue };
            for t in targets.as_array().into_iter().flatten() {
                let Some((tid, tkind)) = ids.get(&text(&t["node"])) else { continue };
                let tk = crate::nodes::kind(tkind).ok_or("unknown step")?;
                let Some(inp) = tk.inputs.get(t["index"].as_u64().unwrap_or(0) as usize).or(tk.inputs.first()) else { continue };
                edges.push(json!({"from": fid, "out": out, "to": tid, "in": inp}));
            }
        }
    }
    nodes.extend(notes);
    let name = if text(&n["name"]).is_empty() { "From n8n".to_string() } else { text(&n["name"]) };
    Ok((json!({"name": name, "nodes": nodes, "edges": edges, "active": false}), remarks))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_n8n_export_comes_across_and_runs() {
        let _h = crate::test_home("n8n");
        let n = json!({"name": "Orders", "nodes": [
            {"parameters": {}, "name": "Start", "type": "n8n-nodes-base.manualTrigger", "typeVersion": 1, "position": [0, 0]},
            {"parameters": {"jsCode": "return [{json: {total: 120, who: 'Ann'}}, {json: {total: 20, who: 'Bo'}}];"}, "name": "Make", "type": "n8n-nodes-base.code", "typeVersion": 2, "position": [200, 0]},
            {"parameters": {"conditions": {"conditions": [{"leftValue": "={{ $json.total }}", "rightValue": 100, "operator": {"type": "number", "operation": "gt"}}], "combinator": "and"}}, "name": "Big?", "type": "n8n-nodes-base.if", "typeVersion": 2, "position": [400, 0]},
            {"parameters": {"assignments": {"assignments": [{"name": "label", "value": "=Big order from {{ $json.who }}", "type": "string"}]}}, "name": "Label", "type": "n8n-nodes-base.set", "typeVersion": 3.4, "position": [600, -80]},
            {"parameters": {"resource": "sheet"}, "name": "Sheet", "type": "n8n-nodes-base.ftp", "typeVersion": 4, "position": [600, 80]},
            {"parameters": {"content": "Remember the tax."}, "name": "Sticky", "type": "n8n-nodes-base.stickyNote", "typeVersion": 1, "position": [0, 200]},
            {"parameters": {"rule": {"interval": [{"field": "weeks", "triggerAtDay": [1, 3], "triggerAtHour": 9, "triggerAtMinute": 30}]}}, "name": "Weekly", "type": "n8n-nodes-base.scheduleTrigger", "typeVersion": 1.2, "position": [0, 400]},
            {"parameters": {"batchSize": 5}, "name": "Loop", "type": "n8n-nodes-base.splitInBatches", "typeVersion": 3, "position": [200, 400]}
        ], "connections": {"Start": {"main": [[{"node": "Make", "type": "main", "index": 0}]]}, "Make": {"main": [[{"node": "Big?", "type": "main", "index": 0}]]}, "Big?": {"main": [[{"node": "Label", "type": "main", "index": 0}], [{"node": "Sheet", "type": "main", "index": 0}]]}, "Weekly": {"main": [[{"node": "Loop", "type": "main", "index": 0}]]}, "Loop": {"main": [[{"node": "Sheet", "type": "main", "index": 0}], [{"node": "Make", "type": "main", "index": 0}]]}}});
        assert!(looks_like(&n));
        let (wf, remarks) = convert(&n).unwrap();
        let ty: Vec<&str> = wf["nodes"].as_array().unwrap().iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(ty, ["trigger.manual", "code.js", "logic.if", "data.set", "logic.noop", "note", "trigger.schedule", "logic.loop", "note"]);
        assert_eq!(wf["nodes"][6]["params"], json!({"mode": "weekly", "time": "09:30", "days": "mon,wed"}));
        assert!(remarks.len() == 1 && remarks[0].contains("ftp"));
        let e: Vec<String> = wf["edges"].as_array().unwrap().iter().map(|e| format!("{}.{}>{}", e["from"].as_str().unwrap(), e["out"].as_str().unwrap(), e["to"].as_str().unwrap())).collect();
        assert!(e.contains(&"n3.true>n4".to_string()) && e.contains(&"n3.false>n5".to_string()) && e.contains(&"n8.done>n5".to_string()) && e.contains(&"n8.loop>n2".to_string()), "{e:?}");
        // It saves and runs as it is.
        let saved = crate::store::save_workflow(wf).unwrap();
        let (_, r) = crate::engine::run(crate::engine::Start { workflow: saved, trigger: Some("n1".into()), ..Default::default() }, crate::store::new_id("r"), Default::default());
        assert_eq!(r.unwrap(), vec![json!({"total": 20, "who": "Bo"})]);
    }

    #[test]
    fn chat_model_steps_fold_into_the_ai_step_and_mcp_trigger_starts() {
        let n = json!({"name": "News", "nodes": [
            {"parameters": {"path": "joycreate"}, "name": "MCP", "type": "@n8n/n8n-nodes-langchain.mcpTrigger", "typeVersion": 1, "position": [0, 0]},
            {"parameters": {"text": "=Summarise {{ $json.title }}"}, "name": "Sum", "type": "@n8n/n8n-nodes-langchain.chainLlm", "typeVersion": 1.4, "position": [200, 0]},
            {"parameters": {"model": "llama3.2:latest", "options": {}}, "name": "Ollama Chat Model", "type": "@n8n/n8n-nodes-langchain.lmChatOllama", "typeVersion": 1, "position": [200, 200]}
        ], "connections": {
            "MCP": {"main": [[{"node": "Sum", "type": "main", "index": 0}]]},
            "Ollama Chat Model": {"ai_languageModel": [[{"node": "Sum", "type": "ai_languageModel", "index": 0}]]}
        }});
        let (wf, remarks) = convert(&n).unwrap();
        let ty: Vec<&str> = wf["nodes"].as_array().unwrap().iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(ty, ["trigger.manual", "ai.ask"], "the model step is folded in, no pass-through left");
        assert_eq!(wf["nodes"][1]["params"]["model"], json!("llama3.2:latest"));
        assert!(remarks.iter().any(|r| r.contains("Ollama") && r.contains("11434")), "{remarks:?}");
        assert!(remarks.iter().any(|r| r.contains("MCP tool")), "{remarks:?}");
        assert_eq!(wf["edges"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn app_steps_and_app_starts_come_across() {
        // Every app and action the table names exists, with the details it fills.
        for (ty, app, action, details) in SERVICES {
            let a = crate::apps::find(app).unwrap_or_else(|| panic!("{ty}: no app {app}"));
            let o = a["ops"].as_array().unwrap().iter().find(|o| o["op"] == *action).unwrap_or_else(|| panic!("{ty}: {app} has no '{action}'"));
            for (ours, _) in *details {
                assert!(!o["fields"][*ours].is_null(), "{ty}: {app} / {action} has no detail {ours}");
            }
            if ty.ends_with("Trigger") || ty.ends_with("#list") {
                assert!(o["items"].is_string(), "{ty}: {app} / {action} is not a list");
            }
        }
        let known = SERVICES.iter().map(|s| s.0.trim_end_matches("#list")).collect::<std::collections::HashSet<_>>().len();
        assert!(known >= 100, "{known}");
        let n = json!({"nodes": [
            {"name": "New row", "type": "n8n-nodes-base.googleSheetsTrigger", "parameters": {"documentId": {"__rl": true, "value": "SHEET1", "mode": "id"}, "sheetName": {"value": "Leads"}, "event": "rowAdded"}},
            {"name": "Read", "type": "n8n-nodes-base.airtable", "parameters": {"operation": "search", "base": {"value": "appX"}, "table": {"value": "People"}}},
            {"name": "Mail", "type": "n8n-nodes-base.gmail", "parameters": {"resource": "message", "operation": "send", "sendTo": "={{ $json.email }}", "subject": "Hi", "message": "Welcome"}},
            {"name": "Old list", "type": "n8n-nodes-base.itemLists", "parameters": {"operation": "limit", "maxItems": 3}}],
            "connections": {"New row": {"main": [[{"node": "Read", "type": "main", "index": 0}]]}, "Read": {"main": [[{"node": "Old list", "type": "main", "index": 0}]]}, "Old list": {"main": [[{"node": "Mail", "type": "main", "index": 0}]]}}});
        let (wf, remarks) = convert(&n).unwrap();
        let nodes = wf["nodes"].as_array().unwrap();
        assert_eq!(nodes.iter().map(|x| x["type"].as_str().unwrap()).collect::<Vec<_>>(), ["trigger.app", "app.call", "app.call", "data.limit"]);
        assert_eq!(nodes[0]["params"], json!({"app": "Google Sheets", "op": "Read rows", "values": [{"name": "spreadsheet_id", "value": "SHEET1"}, {"name": "range", "value": "Leads"}]}));
        assert_eq!((nodes[1]["params"]["op"].as_str().unwrap(), nodes[2]["params"]["values"][0]["value"].as_str().unwrap()), ("List records", "{{ $json.email }}"));
        assert!(remarks.iter().any(|r| r.contains("looks at 'Read rows'")) && remarks.iter().any(|r| r.contains("message / send")), "{remarks:?}");
        assert_eq!(wf["edges"].as_array().unwrap().len(), 3);
    }
}
