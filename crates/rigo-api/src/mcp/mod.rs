//! Servers of the Model Context Protocol, which give tools to the AI: those that
//! users add, over HTTP, and programs that come with this platform.

use std::{
    collections::HashMap,
    env::{var, var_os},
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{CONTENT_TYPE, WWW_AUTHENTICATE},
    redirect::Policy,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, Semaphore},
    time::timeout,
};
use url::Host;
use uuid::Uuid;

use crate::limits::{MAX_MCP_ANSWER, MAX_MCP_CHECKS, MCP_CONNECT_TIMEOUT, MCP_PROGRAM_TIMEOUT, MCP_TIMEOUT};

pub mod access;
pub mod data;
pub mod discover;
pub mod shapes;

/// The tools of the database that each app has. See `data`.
static DATA_TOOLS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("data.json")).expect("tools")
});

/// The name of a tool, as the AI and apps know it.
pub fn full_name(server: &str, tool: &str) -> String {
    format!("mcp_{}_{}", plain(server), plain(tool))
}

pub fn plain(name: &str) -> String {
    name.chars().map(|one| if one.is_ascii_alphanumeric() { one.to_ascii_lowercase() } else { '_' }).collect()
}

/// Why a server did not do what it was asked.
#[derive(Debug, Default)]
pub struct Error {
    pub reason: String,
    /// What it answered, if it was over HTTP.
    pub status: Option<u16>,
    /// How it wants people to sign in.
    pub wanted: Option<String>,
    /// Where they do.
    pub page: Option<String>,
}

impl fmt::Display for Error {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str(&self.reason)
    }
}

impl From<&str> for Error {
    fn from(reason: &str) -> Self {
        reason.to_owned().into()
    }
}

impl From<String> for Error {
    fn from(reason: String) -> Self {
        Self { reason, ..Self::default() }
    }
}

/// Without the address, which may have a secret in it.
impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        let blocked = |error: &(dyn std::error::Error + 'static)| error.is::<Private>();
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&error);
        while let Some(one) = cause {
            if blocked(one) {
                return PRIVATE.into();
            }
            cause = one.source();
        }
        if error.is_timeout() {
            "the server did not answer in time".into()
        } else if error.is_builder() {
            "the address or the credentials cannot be sent".into()
        } else {
            "the server cannot be reached".into()
        }
    }
}

const PRIVATE: &str = "URL targets a private or internal network address";

#[derive(Debug)]
struct Private;

impl fmt::Display for Private {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str(PRIVATE)
    }
}

impl std::error::Error for Private {}

/// Whether an address is not on the internet.
fn is_private(address: IpAddr) -> bool {
    let four = |ip: Ipv4Addr| {
        let [a, b, ..] = ip.octets();
        ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_broadcast() || ip.is_multicast()
            // This network, shared by a provider, and for tests of networks.
            || a == 0 || (a == 100 && (64..128).contains(&b)) || (a == 198 && (b == 18 || b == 19)) || a >= 240
    };
    match address {
        IpAddr::V4(ip) => four(ip),
        IpAddr::V6(ip) => {
            let parts = ip.segments();
            // 6to4 and NAT64 have an address of the older kind in them.
            let within = match parts {
                [0x2002, high, low, ..] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] => Some((high, low)),
                _ => None,
            };
            let within = within.map(|(high, low)| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low)));
            ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_unique_local()
                || ip.is_unicast_link_local() || ip.to_ipv4().or(within).is_some_and(four)
        }
    }
}

/// Finds the addresses of names, without those that are private: a name may lead
/// to one.
struct Public;

impl Resolve for Public {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let public: Vec<_> = found.iter().copied().filter(|address| !is_private(address.ip())).collect();
            if public.is_empty() && !found.is_empty() {
                return Err(Private.into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// Asks servers, but not all.
#[derive(Clone)]
pub struct Reach {
    client: Client,
    /// Whether servers in the same network may be used.
    private: bool,
}

pub struct Mcp {
    reach: Reach,
    /// Where someone who gave access to a server is sent back to.
    returns: String,
    /// New servers that are tried out at once. Others wait for someone to ask.
    pub checks: Arc<Semaphore>,
    /// Access is renewed by one at a time, as some servers take back all of it
    /// when they are asked twice with the same token.
    renewals: [Mutex<()>; 16],
    /// The tools of servers that turns of the AI used not long ago, so that not
    /// each turn has to connect to all of them.
    pub(crate) known: parking_lot::Mutex<HashMap<String, Known>>,
}

pub(crate) struct Known {
    /// When the server was changed.
    pub version: String,
    pub since: Instant,
    pub tools: Arc<Vec<Value>>,
}

impl Mcp {
    pub fn new(private: bool, returns: String) -> Result<Self, reqwest::Error> {
        // A key is for the server that it was given for.
        let policy = Policy::custom(|attempt| {
            let from = attempt.previous().last().map(Url::origin);
            if from == Some(attempt.url().origin()) && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        let mut client = Client::builder().user_agent("rigo-api").redirect(policy).connect_timeout(MCP_CONNECT_TIMEOUT);
        // A proxy finds addresses itself, and may be in this network.
        let proxied = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];
        if !private && proxied.iter().all(|name| var_os(name).is_none_or(|url| url.is_empty())) {
            client = client.dns_resolver(Arc::new(Public));
        }
        let checks = Arc::new(Semaphore::new(MAX_MCP_CHECKS));
        let reach = Reach { client: client.build()?, private };
        Ok(Self { reach, returns, checks, renewals: Default::default(), known: Default::default() })
    }

    pub fn from_env(production: bool) -> Result<Self, reqwest::Error> {
        let setting = |name: &str| var(name).ok().filter(|text| !text.is_empty());
        let host = setting("NEXT_PUBLIC_API_URL").or_else(|| setting("API_URL"));
        let host = host.unwrap_or_else(|| "http://127.0.0.1:4000".into());
        let returns = setting("MCP_OAUTH_REDIRECT_URI")
            .unwrap_or_else(|| format!("{}/connectors/mcp-oauth/callback", host.trim_end_matches('/')));
        let private = setting("DOABLE_MCP_ALLOW_PRIVATE").map_or(!production, |text| text == "true" || text == "1");
        Self::new(private, returns)
    }

    /// Whether servers in the same network may be used.
    pub fn is_private(&self) -> bool {
        self.reach.private
    }

    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, Error> {
        self.reach.request(method, url)
    }
}

impl Reach {
    fn check(&self, url: &str) -> Result<Url, Error> {
        let url = Url::parse(url).map_err(|_| "Invalid URL")?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Invalid URL".into());
        }
        let inside = match url.host() {
            Some(Host::Domain(name)) => {
                let name = name.trim_end_matches('.');
                name == "localhost" || [".localhost", ".local", ".internal"].iter().any(|end| name.ends_with(end))
            }
            Some(Host::Ipv4(ip)) => is_private(ip.into()),
            Some(Host::Ipv6(ip)) => is_private(ip.into()),
            None => true,
        };
        if inside && !self.private { Err(PRIVATE.into()) } else { Ok(url) }
    }

    pub fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, Error> {
        Ok(self.client.request(method, self.check(url)?).timeout(MCP_TIMEOUT))
    }
}

/// How to reach a server.
pub enum Way {
    Http { url: String, headers: Vec<(String, String)> },
    /// As it was before `Http`: answers come in one that never ends.
    Events { url: String, headers: Vec<(String, String)> },
    Program { command: String, args: Vec<String>, env: Vec<(String, String)> },
    /// The database of an app: its project, and who made it.
    Data { project: Option<Uuid>, owner: String },
}

enum Wire {
    Http { url: String, headers: Vec<(String, String)>, session: Option<String> },
    Events { url: String, headers: Vec<(String, String)>, events: Events },
    Program { _child: Child, input: ChildStdin, output: BufReader<ChildStdout> },
    Data,
}

/// A server that said hello. Nothing of it is left when this is dropped.
pub struct Server {
    reach: Reach,
    wire: Wire,
    last: u32,
    pub capabilities: Value,
}

impl Server {
    pub async fn open(mcp: &Mcp, way: Way, name: &str) -> Result<Self, Error> {
        let reach = mcp.reach.clone();
        let wire = match way {
            Way::Http { url, headers } => Wire::Http { url, headers, session: None },
            Way::Events { url, headers } => {
                let (url, events) = subscribe(&reach, &url, &headers).await?;
                Wire::Events { url, headers, events }
            }
            Way::Program { command, args, env } => start(&command, &args, env)?,
            Way::Data { .. } => Wire::Data,
        };
        let mut server = Self { reach, wire, last: 0, capabilities: Value::Null };
        if matches!(server.wire, Wire::Data) {
            server.capabilities = json!({ "tools": { "listChanged": false } });
            return Ok(server);
        }
        let hello = json!({
            "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": name, "version": "1.0.0" },
        });
        let mut answer = server.ask("initialize", hello).await?;
        if let Some(error) = refusal(&answer) {
            return Err(error);
        }
        server.capabilities = answer["result"]["capabilities"].take();
        server.tell("notifications/initialized").await?;
        Ok(server)
    }

    pub async fn tools(&mut self) -> Result<Vec<Value>, Error> {
        if matches!(self.wire, Wire::Data) {
            return Ok(DATA_TOOLS.as_array().cloned().unwrap_or_default());
        }
        let mut answer = self.ask("tools/list", json!({})).await?;
        if let Some(error) = refusal(&answer) {
            return Err(error);
        }
        match answer["result"]["tools"].take() {
            Value::Array(tools) => Ok(tools),
            _ => Ok(Vec::new()),
        }
    }

    /// Uses a tool. What it says is in `content`, also with `isError`.
    pub async fn call(&mut self, tool: &str, arguments: &Value) -> Result<Value, Error> {
        let mut answer = self.ask("tools/call", json!({ "name": tool, "arguments": arguments })).await?;
        if let Some(error) = answer.get("error").filter(|error| !error.is_null()) {
            let code = if error["code"].is_null() { "unknown".into() } else { error["code"].to_string() };
            let more = if error["data"].is_null() { String::new() } else { format!(" (data: {})", error["data"]) };
            let text = format!("Error [{code}]: {}{more}", error["message"].as_str().unwrap_or("the server refused"));
            return Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": true }));
        }
        Ok(answer["result"].take())
    }

    /// Returns `result` or `error`, as the server said it.
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.last += 1;
        let id = self.last;
        let question = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        match &mut self.wire {
            Wire::Http { url, headers, session } => {
                let answer = send(&self.reach, url, headers, session.as_deref(), &question).await?;
                if let Some(given) = answer.headers().get("mcp-session-id").and_then(|id| id.to_str().ok()) {
                    *session = Some(given.to_owned());
                }
                if is_events(&answer) {
                    return Events::new(answer).answer(id).await;
                }
                Ok(serde_json::from_slice(&read(answer).await?).map_err(|_| "the server did not answer with JSON")?)
            }
            Wire::Events { url, headers, events } => {
                let answer = send(&self.reach, url, headers, None, &question).await?;
                // Some answer there.
                let direct = read(answer).await.ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                if let Some(answer) = direct.filter(|answer| answer["id"] == id) {
                    return Ok(answer);
                }
                timeout(MCP_TIMEOUT, events.answer(id)).await.map_err(|_| "the server did not answer in time")?
            }
            Wire::Program { input, output, .. } => {
                write(input, &question).await?;
                let answer = timeout(MCP_PROGRAM_TIMEOUT, heard(output, id)).await;
                answer.map_err(|_| "the program did not answer in time")?
            }
            Wire::Data => Err("its database is asked in another way".into()),
        }
    }

    async fn tell(&mut self, method: &str) -> Result<(), Error> {
        let message = json!({ "jsonrpc": "2.0", "method": method });
        match &mut self.wire {
            // Not all of them want to know.
            Wire::Http { url, headers, session } => {
                let _ = send(&self.reach, url, headers, session.as_deref(), &message).await;
            }
            Wire::Events { url, headers, .. } => {
                let _ = send(&self.reach, url, headers, None, &message).await;
            }
            Wire::Program { input, .. } => write(input, &message).await?,
            Wire::Data => {}
        }
        Ok(())
    }
}

fn refusal(answer: &Value) -> Option<Error> {
    let error = answer.get("error").filter(|error| !error.is_null())?;
    Some(error["message"].as_str().unwrap_or("the server refused").chars().take(500).collect::<String>().into())
}

fn is_events(answer: &Response) -> bool {
    let kind = answer.headers().get(CONTENT_TYPE).and_then(|kind| kind.to_str().ok());
    kind.is_some_and(|kind| kind.contains("text/event-stream"))
}

async fn send(
    reach: &Reach,
    url: &str,
    headers: &[(String, String)],
    session: Option<&str>,
    message: &Value,
) -> Result<Response, Error> {
    let mut request = reach.request(Method::POST, url)?.header("accept", "application/json, text/event-stream");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    accepted(request.json(message).send().await?).await
}

async fn accepted(answer: Response) -> Result<Response, Error> {
    let status = answer.status();
    if status.is_success() {
        return Ok(answer);
    }
    let wanted = answer.headers().get(WWW_AUTHENTICATE).and_then(|text| text.to_str().ok()).map(str::to_owned);
    let body = read(answer).await.unwrap_or_default();
    let page = serde_json::from_slice(&body).ok().and_then(|body: Value| {
        let page = |about: &Value| about["data"]["loginUrl"].as_str().map(str::to_owned);
        page(&body["error"]).or_else(|| page(&body))
    });
    // Someone opens it.
    let page = page.filter(|url| Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https")));
    let body: String = String::from_utf8_lossy(&body).chars().take(500).collect();
    let reason = format!("MCP request failed: {} — {body}", status.as_u16());
    Err(Error { reason, status: Some(status.as_u16()), wanted, page })
}

async fn read(mut answer: Response) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await? {
        if bytes.len() + part.len() > MAX_MCP_ANSWER {
            return Err("the server answered too much".into());
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// Reads `name` and `data` of server-sent events, as they come.
struct Events {
    answer: Response,
    rest: Vec<u8>,
}

impl Events {
    fn new(answer: Response) -> Self {
        Self { answer, rest: Vec::new() }
    }

    async fn line(&mut self) -> Result<Option<String>, Error> {
        let mut seen = 0;
        loop {
            if let Some(end) = self.rest[seen..].iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=seen + end).collect();
                return Ok(Some(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned()));
            }
            seen = self.rest.len();
            match self.answer.chunk().await? {
                Some(part) if seen + part.len() > MAX_MCP_ANSWER => return Err("the server answered too much".into()),
                Some(part) => self.rest.extend_from_slice(&part),
                None if self.rest.is_empty() => return Ok(None),
                // The last one may have no end.
                None => self.rest.push(b'\n'),
            }
        }
    }

    async fn next(&mut self) -> Result<Option<(String, String)>, Error> {
        let (mut name, mut data) = (String::new(), String::new());
        loop {
            let line = self.line().await?;
            match line.as_deref() {
                None if data.is_empty() => return Ok(None),
                None | Some("") if !data.is_empty() => return Ok(Some((name, data))),
                None | Some("") => name.clear(),
                Some(line) => {
                    let (field, value) = line.split_once(':').unwrap_or((line, ""));
                    let value = value.strip_prefix(' ').unwrap_or(value);
                    match field {
                        "event" => value.clone_into(&mut name),
                        "data" if data.len() + value.len() > MAX_MCP_ANSWER => {
                            return Err("the server answered too much".into());
                        }
                        "data" => {
                            if !data.is_empty() {
                                data.push('\n');
                            }
                            data.push_str(value);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn answer(&mut self, id: u32) -> Result<Value, Error> {
        while let Some((_, data)) = self.next().await? {
            if let Ok(answer) = serde_json::from_str::<Value>(&data)
                && answer["id"] == id
            {
                return Ok(answer);
            }
        }
        Err("the server ended without an answer".into())
    }
}

/// Starts listening to a server of the older kind, which says where to write to.
async fn subscribe(reach: &Reach, url: &str, headers: &[(String, String)]) -> Result<(String, Events), Error> {
    let base = reach.check(url)?;
    let mut request = reach.request(Method::GET, url)?.timeout(MCP_PROGRAM_TIMEOUT).header("accept", "text/event-stream");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let work = async {
        let mut events = Events::new(accepted(request.send().await?).await?);
        while let Some((name, data)) = events.next().await? {
            if name != "endpoint" {
                continue;
            }
            let data = data.trim();
            let named = serde_json::from_str::<Value>(data).ok();
            let named = named.as_ref().and_then(|data| data["endpoint"].as_str()).unwrap_or(data);
            let to = base.join(named).map_err(|_| "the server named no address")?;
            // Keys go only to the server that they are for.
            if to.origin() != base.origin() {
                return Err("the server named an address of another one".into());
            }
            return Ok((to.to_string(), events));
        }
        Err(Error::from("the server named no address"))
    };
    timeout(MCP_TIMEOUT, work).await.map_err(|_| "the server did not answer in time")?
}

/// A program gets nothing that is secret in the environment of this one.
const ENVIRONMENT: [&str; 7] =
    ["PATH", "HOME", "NODE_ENV", "LANG", "TERM", "PUPPETEER_EXECUTABLE_PATH", "PUPPETEER_CACHE_DIR"];

fn start(command: &str, args: &[String], env: Vec<(String, String)>) -> Result<Wire, Error> {
    let mut child = Command::new(command)
        .args(args)
        .env_clear()
        .envs(ENVIRONMENT.iter().filter_map(|name| Some((name, var_os(name)?))))
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start {command}: {error}"))?;
    let (input, output) = child.stdin.take().zip(child.stdout.take()).ok_or("the program cannot be talked to")?;
    Ok(Wire::Program { _child: child, input, output: BufReader::new(output) })
}

async fn write(input: &mut ChildStdin, message: &Value) -> Result<(), Error> {
    let written = timeout(MCP_TIMEOUT, input.write_all(format!("{message}\n").as_bytes())).await;
    if matches!(written, Ok(Ok(()))) { Ok(()) } else { Err("the program has ended".into()) }
}

async fn heard(output: &mut BufReader<ChildStdout>, id: u32) -> Result<Value, Error> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut part = (&mut *output).take(MAX_MCP_ANSWER as u64 + 1);
        match part.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return Err("the program has ended".into()),
            Ok(length) if length > MAX_MCP_ANSWER => return Err("the program answered too much".into()),
            Ok(_) => {}
        }
        if let Ok(answer) = serde_json::from_slice::<Value>(&line)
            && answer["id"] == id
        {
            return Ok(answer);
        }
    }
}

/// Gets a small document, or nothing.
async fn document(mcp: &Mcp, url: &str, limit: Duration) -> Option<Value> {
    let request = mcp.request(Method::GET, url).ok()?.timeout(limit).header("accept", "application/json");
    let answer = request.send().await.ok()?;
    if answer.status() != StatusCode::OK {
        return None;
    }
    serde_json::from_slice(&read(answer).await.ok()?).ok().filter(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_servers_on_the_internet() {
        for address in [
            "127.0.0.1", "10.1.2.3", "172.31.0.1", "192.168.1.1", "169.254.169.254", "0.0.0.0", "100.64.0.1", "::1", "::",
            "fe80::1", "fd12::1", "::ffff:127.0.0.1", "::ffff:a9fe:a9fe", "64:ff9b::a00:1", "2002:7f00:1::",
        ] {
            assert!(is_private(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "172.32.0.1", "100.128.0.1", "2606:4700::1111"] {
            assert!(!is_private(address.parse().unwrap()), "{address}");
        }
        let mcp = Mcp::new(false, String::new()).unwrap();
        let refused = |url: &str| mcp.reach.check(url).err().map(|error| error.reason);
        for url in ["http://localhost/a", "http://2130706433/", "http://0x7f.1/", "http://[::1]:80/", "https://db.internal./"] {
            assert_eq!(refused(url).as_deref(), Some(PRIVATE), "{url}");
        }
        assert_eq!(refused("file:///etc/passwd").as_deref(), Some("Invalid URL"));
        assert_eq!(refused("https://mcp.example.com/mcp"), None);
    }

    #[tokio::test]
    async fn a_name_may_lead_to_this_machine() {
        let error = Public.resolve("localhost".parse().unwrap()).await.err().unwrap();
        assert!(error.is::<Private>());
    }

    #[tokio::test]
    async fn programs_are_asked_and_end() {
        let mcp = Mcp::new(false, String::new()).unwrap();
        // Says something else first, and answers only what it knows.
        let script = r#"echo hello; while read -r line; do case "$line" in
            *'"initialize"'*) echo '{"id":1,"result":{"capabilities":{"tools":{}}}}';;
            *tools/list*) echo '{"method":"log"}'; echo '{"id":2,"result":{"tools":[{"name":"'"$KEY$CARGO"'"}]}}'; exit;;
        esac; done"#;
        let way = |script: &str| Way::Program {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("KEY".into(), "a".into())],
        };
        let mut server = Server::open(&mcp, way(script), "test").await.unwrap();
        assert_eq!(server.capabilities, json!({ "tools": {} }));
        assert_eq!(server.tools().await.unwrap(), [json!({ "name": "a" })]);
        assert_eq!(server.tools().await.unwrap_err().reason, "the program has ended");
        assert!(Server::open(&mcp, way("exit 1"), "test").await.is_err());
        let endless = way("head -c 99999999 /dev/zero");
        assert_eq!(Server::open(&mcp, endless, "test").await.err().unwrap().reason, "the program answered too much");
        let missing = Way::Program { command: "/nowhere".into(), args: vec![], env: vec![] };
        assert!(Server::open(&mcp, missing, "test").await.err().unwrap().reason.starts_with("cannot start"));
    }
}
