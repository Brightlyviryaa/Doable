//! Tools of MCP servers that the AI has in a turn: those that the user may use in
//! the project. A server is connected to when it is needed, and let go of at the
//! end of the turn.

use std::{collections::HashMap, sync::Arc, time::Instant};

use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};
use tokio::{sync::Mutex, time::{Duration, sleep, timeout}};
use uuid::Uuid;

use super::{Running, asked::Question, guards::Place};
use crate::{
    App, Shared,
    http::Failure,
    integrations,
    limits::{
        MAX_ASKED_AGAIN, MAX_KNOWN, MAX_KNOWN_SIZE, MAX_OPENING, MAX_READ, MAX_READ_ITEMS, MAX_TURN_SERVERS, MAX_TURN_TOOLS,
        OPENING_TIMEOUT, TOOLS_AGE,
    },
    mcp::{Error, Known, Server, Way, access, data, full_name, shapes},
    params,
    routes::{app_calls::{keep_picture, makes_pictures}, environments},
    supabase,
};

const DISCOVER: &str = "mcp_discover_tools";
/// With more tools than this, the AI also gets one to search them.
const MANY: usize = 100;

#[derive(Clone)]
enum Source {
    Saved,
    Supabase { reference: String, token: String },
}

struct Link {
    id: String,
    name: String,
    at: Source,
    server: Mutex<Option<Server>>,
}

struct One {
    link: usize,
    name: String,
    /// It wants to know who asks.
    asks_who: bool,
}

#[derive(Default)]
pub struct Connected {
    links: Vec<Link>,
    known: HashMap<String, One>,
    pub listed: Vec<Value>,
}

/// A server that is found, but not yet asked anything.
struct Found {
    id: String,
    name: String,
    at: Source,
    version: String,
    /// It is not known what its tools answer.
    is_new: bool,
}

/// What a tool answered, as a text for the AI.
fn text(answer: &Value) -> String {
    let parts = answer["content"].as_array().into_iter().flatten().map(|part| match part["type"].as_str() {
        Some("text") => part["text"].as_str().unwrap_or_default().to_owned(),
        Some("image") => format!("[Image: {}]", part["mimeType"].as_str().unwrap_or("?")),
        Some("resource") => {
            let resource = &part["resource"];
            let text = resource["text"].as_str().map(str::to_owned);
            text.unwrap_or_else(|| format!("[Resource: {}]", resource["uri"].as_str().unwrap_or("?")))
        }
        _ => "[Unknown content]".into(),
    });
    parts.collect::<Vec<_>>().join("\n")
}

/// Without what is for the program that shows it.
fn strip(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(strip),
        Value::Object(fields) => {
            fields.retain(|name, _| name != "_meta" && name != "_instructions");
            fields.values_mut().for_each(strip);
        }
        _ => {}
    }
}

/// Long lists are cut: the AI writes a program that will get all of them.
fn shorten(text: String) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(&text) else { return text };
    if !value.is_object() && !value.is_array() {
        return text;
    }
    strip(&mut value);
    let short = value.to_string();
    if short.len() <= MAX_READ {
        return short;
    }
    for list in value.as_object_mut().into_iter().flat_map(|fields| fields.values_mut()).filter_map(Value::as_array_mut) {
        if list.len() > MAX_READ_ITEMS {
            let more = list.len() - MAX_READ_ITEMS;
            list.truncate(MAX_READ_ITEMS);
            let note = format!("…({more} more items omitted from this build-time shape preview; the app fetches all at runtime)");
            list.push(note.into());
        }
    }
    value.to_string()
}

/// The database of the app is there from the first turn on.
async fn add_database(app: &App, place: &Place) -> Result<(), Failure> {
    const QUERY: &str = "
        WITH made AS (
          INSERT INTO mcp_connectors (workspace_id, project_id, created_by, scope, name, description, transport_type,
            server_command, server_args, auth_type, status, capabilities_cache)
          SELECT $1, $2, $3, 'project', 'Doable Per-App Database',
            'Built-in: per-project PGlite. Use data.query for runtime DML, data.migrate for schema.', 'stdio',
            'builtin:data', '{}', 'none', 'active', '{\"tools\":{\"listChanged\":false}}'
          WHERE NOT EXISTS (SELECT FROM mcp_connectors WHERE project_id = $2 AND server_command = 'builtin:data')
          RETURNING id)
        INSERT INTO mcp_tool_overrides (connector_id, tool_name, enabled, workspace_id, project_id)
        SELECT id, tool, true, $1, $2 FROM made,
          unnest(ARRAY['data.query', 'data.exec', 'data.migrate', 'data.schema', 'data.inspect']) AS tool
        ON CONFLICT DO NOTHING";
    app.db.all(QUERY, params![&place.workspace, place.project, place.user]).await?;
    Ok(())
}

async fn keys(app: &App, place: &Place, connection: Option<&Value>) -> Result<Value, Failure> {
    let Some(id) = connection.and_then(|row| row["id"].as_str()) else { return Ok(Value::Null) };
    Ok(integrations::credentials(app, id, &place.workspace).await?.unwrap_or_default())
}

/// The server of Supabase itself, for a project there that is connected.
async fn supabase_server(app: &App, place: &Place) -> Result<Option<Found>, Failure> {
    const CONNECTED: &str = "
        SELECT id, integration_id AS service, metadata->>'projectRef' AS reference FROM integration_connections
        WHERE workspace_id = $1 AND status = 'active' AND integration_id IN ('supabase', $4)
          AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR scope = 'user' AND user_id = $3)
        ORDER BY scope DESC, updated_at DESC";
    let values = params![&place.workspace, place.project, place.user, supabase::ACCOUNT];
    let rows = app.db.all(CONNECTED, values).await?;
    let of = |service: &str| rows.iter().find(|row| row["service"] == service);
    let Some(own) = of("supabase") else { return Ok(None) };
    let Some(reference) = own["reference"].as_str().filter(|id| supabase::is_reference(id)) else { return Ok(None) };
    let given = |keys: &Value, names: [&str; 2]| {
        let mut found = names.iter().filter_map(|name| keys[*name].as_str());
        found.find(|key| !key.is_empty()).map(str::to_owned)
    };
    const ACCESS: [&str; 2] = ["access_token", "accessToken"];
    let saved = keys(app, place, Some(own)).await?;
    // Access to an account can also make tables; the key of a project cannot.
    let mut token = given(&saved, ACCESS);
    if token.is_none() {
        token = supabase::token(app, place.user, &place.workspace).await?;
    }
    if token.is_none() {
        token = given(&keys(app, place, of(supabase::ACCOUNT)).await?, ACCESS);
    }
    let Some(token) = token.or_else(|| given(&saved, ["serviceRoleKey", "service_role_key"])) else { return Ok(None) };
    Ok(Some(Found {
        id: format!("virtual-supabase-{}", own["id"].as_str().unwrap_or_default()),
        name: "Supabase".into(),
        version: reference.to_owned(),
        at: Source::Supabase { reference: reference.to_owned(), token },
        is_new: false,
    }))
}

async fn find(app: &App, place: &Place) -> Result<Vec<Found>, Failure> {
    // Programs of this platform tell what they answer themselves.
    const SERVERS: &str = "
        SELECT id, name, updated_at::text AS version,
          coalesce(server_command, '') NOT LIKE 'builtin:%' AND name <> ALL (
            ARRAY['Presentation Builder', 'Spreadsheet Builder', 'Markdown Builder', 'PDF Builder', 'NotebookLM'])
            AND (capabilities_cache->'tools'->'shapesV3' IS DISTINCT FROM 'true'
              OR coalesce(jsonb_array_length(capabilities_cache->'tools'->'list'), 0) = 0) AS is_new
        FROM mcp_connectors
        WHERE workspace_id = $1 AND status = 'active'
          AND (scope = 'workspace' OR scope = 'project' AND project_id = $2 OR scope = 'user' AND created_by = $3)
          AND ($4::uuid IS NULL OR server_command = 'builtin:data'
            OR NOT EXISTS (SELECT FROM environment_connector_refs WHERE environment_id = $4)
            OR id IN (SELECT connector_id FROM environment_connector_refs WHERE environment_id = $4))
        ORDER BY scope, name, id LIMIT $5";
    let chosen = environments::chosen(app, &place.workspace, place.project).await?;
    let chosen = chosen.as_ref().and_then(|(environment, _)| environment["id"].as_str());
    let values = params![&place.workspace, place.project, place.user, chosen, MAX_TURN_SERVERS as i64];
    let field = |row: &Value, name: &str| row[name].as_str().unwrap_or_default().to_owned();
    let mut found: Vec<_> = app.db.all(SERVERS, values).await?.iter().map(|row| Found {
        id: field(row, "id"), name: field(row, "name"), at: Source::Saved, version: field(row, "version"),
        is_new: row["is_new"] == true,
    }).collect();
    match supabase_server(app, place).await {
        Ok(one) => found.extend(one),
        Err(error) => tracing::warn!("the server of Supabase is not used: {}", error.reason()),
    }
    Ok(found)
}

impl Source {
    async fn open(&self, app: &App, id: &str, user: Uuid, renew: bool) -> Result<Server, Error> {
        match self {
            Self::Saved => match access::open(app, id, Some(user), renew).await {
                Ok(opened) => opened,
                Err(failure) => Err(failure.reason().into()),
            },
            Self::Supabase { reference, token } => {
                let env = [("SUPABASE_ACCESS_TOKEN", token), ("SUPABASE_PROJECT_REF", reference)];
                let way = Way::Program {
                    command: "npx".into(),
                    args: ["-y", "@supabase/mcp-server-supabase@latest", "--project-ref", reference].map(str::to_owned).into(),
                    env: env.map(|(name, value)| (name.to_owned(), value.clone())).into(),
                };
                Server::open(&app.mcp, way, "doable").await
            }
        }
    }
}

/// The tools of a server, which is connected to if they are not known. Also saves
/// what they answer, for programs that the AI writes.
async fn tools(app: &App, found: &Found, user: Uuid) -> Result<(Option<Server>, Arc<Vec<Value>>), Error> {
    if !found.is_new
        && let Some(known) = app.mcp.known.lock().get(&found.id)
        && known.version == found.version
        && known.since.elapsed() < TOOLS_AGE
    {
        return Ok((None, known.tools.clone()));
    }
    let open = async {
        let mut server = found.at.open(app, &found.id, user, false).await?;
        let tools = server.tools().await?;
        Ok::<_, Error>((server, tools))
    };
    let opened = timeout(OPENING_TIMEOUT, async {
        match open.await {
            Ok(opened) => Ok(opened),
            Err(error) if error.status == Some(401) => Err(error),
            Err(_) => {
                sleep(Duration::from_secs(1)).await;
                let mut server = found.at.open(app, &found.id, user, false).await?;
                let tools = server.tools().await?;
                Ok((server, tools))
            }
        }
    });
    let (mut server, tools) = opened.await.map_err(|_| "the server did not answer in time")??;
    let mut version = found.version.clone();
    if found.is_new {
        let shapes = shapes::find(&mut server, &tools).await;
        const SAVE: &str = "
            UPDATE mcp_connectors SET capabilities_cache = $2, last_connected_at = now(), error_message = NULL,
              updated_at = now()
            WHERE id = $1 AND status = 'active' RETURNING updated_at::text AS version";
        let mut list = access::summaries(&tools);
        for tool in &mut list {
            if let Some(shape) = tool["name"].as_str().and_then(|name| shapes.get(name)) {
                tool["outputShape"] = shape.clone();
            }
        }
        let cache = json!({ "tools": { "count": list.len(), "shapesV3": true, "list": list } });
        match app.db.one(SAVE, params![&found.id, crate::db::json(&cache)]).await {
            Ok(row) => version = row.and_then(|row| Some(row["version"].as_str()?.to_owned())).unwrap_or(version),
            Err(error) => tracing::warn!("the tools of {} were not saved: {error:#}", found.name),
        }
    }
    let tools = Arc::new(tools);
    if tools.iter().map(|tool| tool.to_string().len()).sum::<usize>() <= MAX_KNOWN_SIZE {
        let mut known = app.mcp.known.lock();
        known.retain(|_, one| one.since.elapsed() < TOOLS_AGE);
        if known.len() < MAX_KNOWN || known.contains_key(&found.id) {
            known.insert(found.id.clone(), Known { version, since: Instant::now(), tools: tools.clone() });
        }
    }
    Ok((Some(server), tools))
}

impl Connected {
    pub async fn open(app: &Shared, place: &Place) -> Result<Self, Failure> {
        if app.turns.app_db {
            add_database(app, place).await?;
        }
        let asked = find(app, place).await?.into_iter().map(|found| {
            let (app, user) = (app.clone(), place.user);
            async move {
                let tools = tools(&app, &found, user).await;
                (found, tools)
            }
            .boxed()
        });
        let asked: Vec<_> = asked.collect();
        let answers: Vec<_> = stream::iter(asked).buffered(MAX_OPENING).collect().await;
        let mut all = Self::default();
        for (found, tools) in answers {
            match tools {
                Ok((server, tools)) => all.add(found, server, &tools),
                Err(error) => tracing::warn!("the AI cannot use the server {}: {error}", found.name),
            }
        }
        if all.known.len() > MANY {
            let tool = json!({
                "name": DISCOVER,
                "description": format!(
                    "Search {} available MCP tools across {} servers: {}. Use this to find relevant tools by keyword before \
                     calling them. All listed tools are directly callable.",
                    all.known.len(), all.links.len(), all.servers()
                ),
                "parameters": { "type": "object", "required": ["query"], "properties": {
                    "query": { "type": "string",
                        "description": "Search keyword to find relevant MCP tools (e.g., 'database', 'file', 'search', 'create')" },
                    "connector": { "type": "string", "description": "Optional: filter by connector name" },
                } },
            });
            all.listed.insert(0, tool);
        }
        Ok(all)
    }

    fn add(&mut self, found: Found, server: Option<Server>, tools: &[Value]) {
        for tool in tools {
            let Some(name) = tool["name"].as_str() else { continue };
            let full = full_name(&found.name, name);
            // Two servers may have the same name. The runtime takes each tool once.
            if self.known.len() >= MAX_TURN_TOOLS || self.known.contains_key(&full) {
                continue;
            }
            let about = tool["description"].as_str().filter(|about| !about.is_empty());
            let about = about.map_or_else(
                || format!("MCP tool from {}: {name}", found.name),
                |about| format!("[MCP: {}] {about}", found.name),
            );
            self.listed.push(json!({ "name": full, "description": about, "parameters": tool["inputSchema"] }));
            let asks_who = tool["inputSchema"]["properties"].get("user_token").is_some();
            self.known.insert(full, One { link: self.links.len(), name: name.to_owned(), asks_who });
        }
        self.links.push(Link { id: found.id, name: found.name, at: found.at, server: Mutex::new(server) });
    }

    /// How many tools each has, in words.
    fn servers(&self) -> String {
        let count = |at: usize| self.known.values().filter(|one| one.link == at).count();
        let links = self.links.iter().enumerate();
        links.map(|(at, link)| format!("{} ({} tools)", link.name, count(at))).collect::<Vec<_>>().join(", ")
    }

    pub fn has(&self, tool: &str) -> bool {
        self.known.contains_key(tool) || (tool == DISCOVER && self.known.len() > MANY)
    }

    fn search(&self, given: &Value) -> Value {
        let lower = |name: &str| given[name].as_str().unwrap_or_default().to_lowercase();
        let (query, server) = (lower("query"), lower("connector"));
        let has = |text: &str| text.to_lowercase().contains(&query);
        let mut found = Vec::new();
        for tool in &self.listed {
            let Some((full, one)) = tool["name"].as_str().and_then(|name| Some((name, self.known.get(name)?))) else { continue };
            let link = &self.links[one.link].name;
            let about = tool["description"].as_str().unwrap_or_default();
            let wants: Vec<_> = tool["parameters"]["properties"].as_object().into_iter().flatten().map(|(name, _)| name).collect();
            if link.to_lowercase().contains(&server)
                && (has(&one.name) || has(about) || has(link) || wants.iter().any(|name| has(name)))
            {
                found.push(json!({
                    "toolName": full, "connector": link, "originalName": one.name, "description": about, "parameters": wants,
                }));
            }
        }
        let count = found.len();
        found.truncate(10);
        let message = match count {
            0 => {
                let why = format!("No MCP tools matching \"{query}\". Available connectors: {}", self.servers());
                return json!({ "results": [], "message": why });
            }
            1..=10 => format!("Found {count} matching tool(s). You can call them directly by their toolName."),
            _ => format!("Showing 10 of {count} matches. Refine your query for more specific results."),
        };
        json!({ "results": found, "totalMatches": count, "message": message })
    }

    async fn call(&self, app: &App, user: Uuid, link: &Link, tool: &str, given: &Value) -> Result<Value, Error> {
        // Taken out, so that one that was left in the middle of an answer is not used
        // again.
        let mut held = link.server.lock().await;
        let mut renew = false;
        if let Some(mut server) = held.take() {
            match server.call(tool, given).await {
                Ok(answer) => {
                    *held = Some(server);
                    return Ok(answer);
                }
                // It has forgotten this program, or wants new access.
                Err(error) if matches!(error.status, Some(401 | 404)) => renew = error.status == Some(401),
                Err(error) => return Err(error),
            }
        } else if matches!(link.at, Source::Saved) {
            match access::way(app, &link.id, Some(user), false).await {
                Ok(Ok(Way::Data { project, owner })) => {
                    // It can do several things at once.
                    drop(held);
                    return data::call(app, project, &owner, tool, given).await;
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => return Err(error),
                Err(failure) => return Err(failure.reason().into()),
            }
        }
        let mut server = link.at.open(app, &link.id, user, renew).await?;
        let mut answer = server.call(tool, given).await;
        if !renew && answer.as_ref().is_err_and(|error| error.status == Some(401)) {
            server = link.at.open(app, &link.id, user, true).await?;
            answer = server.call(tool, given).await;
        }
        if answer.is_ok() {
            *held = Some(server);
        }
        answer
    }

    /// Uses a tool: `result`, and `resources` that are shown to the user.
    pub async fn run(&self, app: &App, place: &Place, running: &Running, tool: &str, given: &Value) -> Value {
        let Some(one) = self.known.get(tool) else { return json!({ "result": self.search(given) }) };
        let link = &self.links[one.link];
        let mut given = if given.is_object() { given.clone() } else { json!({}) };
        if one.asks_who && given["user_token"].as_str().is_none_or(str::is_empty) {
            given["user_token"] = place.user.to_string().into();
        }
        running.trace.note("mcp_call", &json!({ "connector": link.name, "tool": one.name, "args": given }));
        let start = Instant::now();
        let mut answer = self.call(app, place.user, link, &one.name, &given).await;
        for _ in 0..MAX_ASKED_AGAIN {
            let Some(question) = answer.as_ref().ok().and_then(Question::read) else { break };
            let Some(said) = running.asked.ask(place.project, &link.id, &question).await else {
                const NO_ANSWER: &str = "The user did not answer, so no choice was made and the action was not completed. \
                    Let the user know, and ask again if they still want it.";
                if !answer.as_ref().is_ok_and(|answer| answer["isError"] == true) {
                    answer = Ok(json!({ "content": [{ "type": "text", "text": NO_ANSWER }] }));
                }
                break;
            };
            if question.is_no(&said) {
                break;
            }
            question.put(&said, &mut given);
            answer = self.call(app, place.user, link, &one.name, &given).await;
        }
        let failed = match &answer {
            Ok(answer) => (answer["isError"] == true).then(|| text(answer)),
            Err(error) if error.status == Some(401) => Some(format!(
                "MCP tool call failed: {} requires re-authentication. The user has to connect it again in its settings.", link.name
            )),
            Err(error) => Some(format!("MCP tool call failed: {error}")),
        };
        running.trace.note("mcp_result", &json!({
            "connector": link.name, "tool": one.name, "durationMs": start.elapsed().as_millis() as u64, "error": failed,
        }));
        if let Some(error) = failed {
            return json!({ "result": { "success": false, "error": error } });
        }
        let mut answer = answer.unwrap_or_default();
        if makes_pictures(&one.name) && let Err(error) = keep_picture(app, place.project, &mut answer["content"]).await {
            tracing::warn!("cannot keep a picture for project {}: {error}", place.project);
        }
        let parts = answer["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "resource");
        let shown = parts.filter(|part| part["resource"]["uri"].as_str().is_some_and(|uri| uri.starts_with("ui://")));
        let resources: Vec<_> = shown.map(|part| {
            json!({ "connectorId": link.id, "toolName": one.name, "resource": part["resource"] })
        }).collect();
        json!({ "result": { "success": true, "result": shorten(text(&answer)) }, "resources": resources })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answers_are_cut() {
        assert_eq!(shorten("words {".into()), "words {");
        assert_eq!(shorten(r#"{"a":[{"_meta":1,"b":2}]}"#.into()), r#"{"a":[{"b":2}]}"#);
        let long = json!({ "rows": (0..5000).collect::<Vec<_>>(), "count": 5000 }).to_string();
        let short: Value = serde_json::from_str(&shorten(long)).unwrap();
        assert_eq!((short["rows"].as_array().unwrap().len(), &short["count"]), (26, &json!(5000)));
        assert!(short["rows"][25].as_str().unwrap().starts_with("…(4975 more"));
    }

    #[test]
    fn many_tools_can_be_searched() {
        let mut all = Connected::default();
        let tools: Vec<_> = (0..60).map(|at| json!({ "name": format!("get-{at}"), "description": "Gets" })).collect();
        for name in ["My Files", "Other", "other"] {
            let found = Found { id: name.into(), name: name.into(), at: Source::Saved, version: String::new(), is_new: false };
            all.add(found, None, &tools);
        }
        assert!(all.has("mcp_my_files_get_1") && all.has(DISCOVER) && !all.has("mcp_x"));
        assert_eq!(all.known.len(), 120, "the third has the same names");
        let found = all.search(&json!({ "query": "GET-1", "connector": "files" }));
        assert_eq!((found["results"].as_array().unwrap().len(), &found["totalMatches"]), (10, &json!(11)));
        assert_eq!(found["results"][0]["toolName"], "mcp_my_files_get_1");
        assert!(all.search(&json!({ "query": "none" }))["message"].as_str().unwrap().contains("My Files (60 tools)"));
    }
}
