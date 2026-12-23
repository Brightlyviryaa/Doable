//! The whole server with a real Chrome and a stand-in for Google. Skipped where
//! there is no Chrome.

use std::{collections::HashMap, sync::{Arc, atomic::{AtomicUsize, Ordering::SeqCst}}, time::Duration};

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use reqwest::Client;
use rigo_notebooks::{browser::Google, http::router, jobs::Jobs, people::People, pipe::{Answers, serve}, tools::App, work::Work};
use serde_json::{Value, json};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::TcpListener, sync::Semaphore};

const VIDEO: &str = "https://www.youtube.com/watch?v=1";
const PAGE: &str = r#"<html><script>window.x = {"SNlM0e":"token:1","FdrFJe":"-5","cfb2h":"boq_labs-tailwind-frontend_1"}</script></html>"#;

/// What Google knows.
#[derive(Default)]
struct Fake {
    /// Notebooks, with the sources of each.
    notebooks: Mutex<Vec<(String, String, Vec<String>)>>,
    /// Infographics, with how many looks they still take.
    drawings: Mutex<Vec<(String, usize)>>,
    base: Mutex<String>,
    pages: AtomicUsize,
    made: AtomicUsize,
    /// Nobody is signed in any more.
    is_out: Mutex<bool>,
    /// Sources come without a title.
    is_mute: Mutex<bool>,
}

fn id(kind: u8, number: usize) -> String {
    format!("{kind:08}-0000-4000-8000-{number:012}")
}

fn signed_in(fake: &Fake, headers: &HeaderMap) -> bool {
    let cookies = headers.get("cookie").and_then(|cookies| cookies.to_str().ok()).unwrap_or_default();
    // One that is only for this host, too.
    !*fake.is_out.lock() && cookies.contains("SID=ani") && cookies.contains("OSID=here")
}

async fn page(State(fake): State<Arc<Fake>>, headers: HeaderMap) -> Response {
    assert_eq!(headers["user-agent"], "Browser of Ani");
    fake.pages.fetch_add(1, SeqCst);
    if signed_in(&fake, &headers) {
        return Html(PAGE).into_response();
    }
    Redirect::to(&fake.base.lock().replace("127.0.0.1", "localhost").replace("/x", "/login")).into_response()
}

type Fields = Query<HashMap<String, String>>;

async fn batch(State(fake): State<Arc<Fake>>, headers: HeaderMap, Query(query): Fields, Form(form): Form<HashMap<String, String>>) -> String {
    assert_eq!((&headers["x-same-domain"], &*query["bl"], &*query["f.sid"]), (&"1".parse::<header::HeaderValue>().unwrap(), "boq_labs-tailwind-frontend_1", "-5"));
    assert_eq!(form["at"], "token:1");
    let asked: Value = serde_json::from_str(&form["f.req"]).unwrap();
    let name = asked[0][0][0].as_str().unwrap().to_owned();
    assert_eq!(query["rpcids"], name);
    let row = |inner: Value, code: Value| {
        let inner = if inner.is_null() { inner } else { inner.to_string().into() };
        format!(")]}}'\n\n99\n{}\n25\n[[\"e\",4]]\n", json!([["wrb.fr", name, inner, null, null, code, "generic"], ["di", 9]]))
    };
    if !signed_in(&fake, &headers) {
        return row(json!(null), json!([16]));
    }
    let asked: Value = serde_json::from_str(asked[0][0][1].as_str().unwrap()).unwrap();
    let is_mute = *fake.is_mute.lock();
    let sources = |urls: &[String]| urls.iter().enumerate().map(|(at, url)| {
        json!([[id(2, at)], if is_mute { "" } else { "A video" }, [0, 0, 0, 0, 0, [url]]])
    }).collect::<Vec<_>>();
    let mut notebooks = fake.notebooks.lock();
    let answer = match &*name {
        "wXbhsf" => {
            let all = notebooks.iter().map(|(id, title, urls)| json!([title, sources(urls), id, "📓"]));
            json!([all.collect::<Vec<_>>()])
        }
        "CCqFvf" => {
            let new = id(1, fake.made.fetch_add(1, SeqCst) + 10);
            notebooks.push((new.clone(), String::new(), vec![]));
            json!(["", null, new])
        }
        "izAoDd" => {
            let one = notebooks.iter_mut().find(|one| one.0 == asked[1]).unwrap();
            one.2.push(asked[0][0][7][0].as_str().unwrap().into());
            json!([[[[id(2, one.2.len() - 1)], "A video"]]])
        }
        "rLM1Ne" => match notebooks.iter().find(|one| one.0 == asked[0]) {
            Some((_, title, urls)) => json!([[title, sources(urls)]]),
            None => json!(null),
        },
        "gArtLc" => {
            let base = fake.base.lock().clone();
            let mut drawings = fake.drawings.lock();
            let all = drawings.iter_mut().map(|(id, looks)| {
                let picture = (*looks == 0).then(|| format!("{base}/picture/{id}"));
                *looks = looks.saturating_sub(1);
                json!([id, "Drawing", 7, [[["s"]]], [null, [picture]]])
            });
            json!([all.collect::<Vec<_>>()])
        }
        "R7cb6c" => {
            let mut drawings = fake.drawings.lock();
            let new = id(3, drawings.len());
            drawings.insert(0, (new.clone(), 2));
            json!([[new]])
        }
        _ => unreachable!("{name}"),
    };
    row(answer, json!(null))
}

async fn talk(Form(form): Form<HashMap<String, String>>) -> String {
    let asked: Value = serde_json::from_str(&form["f.req"]).unwrap();
    let asked: Value = serde_json::from_str(asked[1].as_str().unwrap()).unwrap();
    let part = |text: String| json!([["wrb.fr", null, json!([[text, null, [id(2, 0)]], null, 1]).to_string()]]);
    let last = format!("You asked “{}” of {}", asked[1].as_str().unwrap(), asked[7].as_str().unwrap());
    format!(")]}}'\n\n50\n{}\n90\n{}\n", part("Thinking".into()), part(last))
}

/// First leads elsewhere, as the servers of pictures do. The answer is a file to
/// save.
async fn picture(headers: HeaderMap) -> Response {
    let cookies = headers.get("cookie").map(|cookies| cookies.to_str().unwrap()).unwrap_or_default();
    assert_eq!(headers["user-agent"], "Browser of Ani");
    assert!(headers["accept"].to_str().unwrap().starts_with("image/webp") && cookies.contains("SID=ani"), "{headers:?}");
    Redirect::to("/file").into_response()
}

async fn file() -> Response {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(2000, 1000).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let headers = [(header::CONTENT_TYPE, "application/octet-stream"), (header::CONTENT_DISPOSITION, "attachment; filename=a.png")];
    (headers, bytes.into_inner()).into_response()
}

struct Test {
    fake: Arc<Fake>,
    app: Arc<App>,
    url: String,
    client: Client,
    _folder: tempfile::TempDir,
}

impl Test {
    async fn start() -> Option<Self> {
        if !rigo_chrome::is_installed() {
            eprintln!("skipped: there is no Chrome");
            return None;
        }
        let fake = Arc::new(Fake::default());
        let google = Router::new()
            .route("/", get(page))
            .route("/login", get(|| async { Html("Sign in") }))
            .route("/_/LabsTailwindUi/data/batchexecute", post(batch))
            .route("/_/LabsTailwindUi/data/google.internal.labs.tailwind.orchestration.v1.LabsTailwindOrchestrationService/GenerateFreeFormStreamed", post(talk))
            .route("/picture/{id}", get(picture))
            .route("/file", get(file))
            .with_state(fake.clone());
        let listen = async |router: Router| {
            // Also as localhost, which is another server for Chrome.
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            url
        };
        let base = listen(google).await;
        *fake.base.lock() = base.clone();
        let folder = tempfile::tempdir().unwrap();
        let pace = Duration::from_millis(20);
        let app = Arc::new(App {
            people: People::new(vec!["127.0.0.1".into()]),
            work: Arc::new(Work { google: Google::new(&base), pictures: "127.0.0.1".into(), settle: pace, look: pace }),
            jobs: Arc::new(Jobs::new(folder.path().to_owned())),
            public: "https://notes.example.com".into(),
            calls: Semaphore::new(4),
        });
        let url = listen(router(app.clone(), true)).await;
        Some(Self { fake, app, url, client: Client::builder().no_proxy().build().unwrap(), _folder: folder })
    }

    async fn sync(&self, token: &str) {
        let cookie = |name: &str, value: &str| json!({ "name": name, "value": value, "domain": "127.0.0.1", "path": "/", "secure": false });
        let cookies = json!([cookie("SID", "ani"), cookie("OSID", "here"), { "name": "__Host-x", "value": "\n", "domain": "127.0.0.1" }]);
        let body = json!({ "cookies": cookies, "user_token": token });
        let request = self.client.post(format!("{}/sync-cookies", self.url)).header("user-agent", "Browser of Ani");
        let answer: Value = request.json(&body).send().await.unwrap().json().await.unwrap();
        assert_eq!(answer, json!({ "success": true, "count": 3, "user_token": token, "mode": "per-user" }));
    }

    async fn call(&self, tool: &str, mut given: Value) -> Value {
        given["user_token"] = "ani".into();
        let message = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": tool, "arguments": given } });
        let answer = self.client.post(format!("{}/mcp", self.url)).json(&message).send().await.unwrap();
        let mut answer: Value = answer.json().await.unwrap();
        assert_eq!(answer["id"], 7);
        answer["result"].take()
    }

    async fn end(self) {
        self.app.work.google.stop().await;
    }
}

fn text(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap()
}

fn asked(answer: &Value) -> &Value {
    &answer["structuredContent"]["userInputRequest"]
}

#[tokio::test(flavor = "multi_thread")]
async fn questions_go_to_the_right_notebook() {
    let Some(test) = Test::start().await else { return };
    let video = json!({ "url": VIDEO });
    assert_eq!(asked(&test.call("generate_summary", video.clone()).await)["kind"], "reauth_required");
    assert_eq!(text(&test.call("get_active_notebook", json!({})).await), "null");
    test.sync("ani").await;

    // Two at once make one notebook.
    let (one, two) = tokio::join!(test.call("generate_summary", video.clone()), test.call("generate_summary", video.clone()));
    let expected = format!("📝 **Summary Generated**\n\nYou asked “give me summary of the video” of {}", id(1, 10));
    assert_eq!((text(&one), text(&two)), (&*expected, &*expected));
    assert_eq!(test.fake.made.load(SeqCst), 1);
    let answer = test.call("ask_question", json!({ "question": "Why \"so\"?\u{2028}</script>" })).await;
    assert!(text(&answer).ends_with(&format!("You asked “Why \"so\"?\u{2028}</script>” of {}", id(1, 10))), "{answer}");
    let pages = test.fake.pages.load(SeqCst);
    assert!(pages <= 6, "pages are used again: {pages}");
    let active: Value = serde_json::from_str(text(&test.call("get_active_notebook", json!({})).await)).unwrap();
    assert_eq!((&active["url"], &active["notebookId"]), (&json!(VIDEO), &json!(id(1, 10))));

    // One that is gone is made again.
    test.fake.notebooks.lock().clear();
    assert!(text(&test.call("generate_summary", video.clone()).await).ends_with(&id(1, 11)));

    // Of several, the user chooses.
    let same = |number: usize, title: &str| (id(1, number), title.to_owned(), vec!["https://other".into(), VIDEO.into()]);
    *test.fake.notebooks.lock() = vec![same(1, "First"), same(2, "")];
    let answer = test.call("generate_summary", video.clone()).await;
    assert_eq!(asked(&answer)["resubmit"]["param"], "notebook_id");
    assert_eq!(asked(&answer)["choices"][1], json!({ "label": "(untitled notebook)", "value": id(1, 2) }));
    let answer = test.call("generate_summary", json!({ "url": VIDEO, "notebook_id": id(1, 2) })).await;
    assert!(text(&answer).ends_with(&id(1, 2)), "{answer}");
    let answer = test.call("generate_summary", video.clone()).await;
    assert!(text(&answer).ends_with(&id(1, 2)), "it is remembered: {answer}");

    let address = format!("https://notebooklm.google.com/notebook/{}", id(1, 1));
    let answer = test.call("list_sources", json!({ "url": address })).await;
    assert!(text(&answer).contains(&format!("- **A video** (youtube)\n  Link: [Open]({VIDEO}) | ID: `{}`", id(2, 1))), "{answer}");
    let answer = test.call("list_notebooks", json!({})).await;
    assert!(text(&answer).starts_with("📓 **2 Notebook(s)**\n\n**📓 First**"), "{answer}");

    // A video that cannot be read is not remembered.
    *test.fake.is_mute.lock() = true;
    let answer = test.call("generate_summary", json!({ "url": "https://youtu.be/2" })).await;
    assert!(answer["isError"] == true && text(&answer).contains("could not be imported"), "{answer}");
    for (tool, given) in [
        ("generate_summary", json!({ "url": "file:///etc/passwd" })), ("ask_question", json!({ "url": VIDEO })),
        ("list_sources", json!({ "url": VIDEO })), ("generate_summary", json!({ "url": VIDEO, "notebook_id": "x" })),
        ("nothing", json!({})),
    ] {
        assert_eq!(test.call(tool, given.clone()).await["isError"], true, "{tool} {given}");
    }
    test.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn infographics_are_drawn_once() {
    let Some(test) = Test::start().await else { return };
    test.sync("ani").await;
    let video = json!({ "video_url": VIDEO });
    let answer = test.call("generate_infographic", video.clone()).await;
    let about: Value = serde_json::from_str(text(&answer)).unwrap();
    let job = about["job_id"].as_str().unwrap();
    assert_eq!((&about["status"], &about["image_url"]), (&json!("completed"), &json!(format!("https://notes.example.com/infographic-image/{job}"))));
    let picture = test.client.get(format!("{}/infographic-image/{job}", test.url)).send().await.unwrap();
    assert_eq!(picture.headers()["content-type"], "image/jpeg");
    assert_eq!(image::load_from_memory(&picture.bytes().await.unwrap()).unwrap().width(), 1024);
    assert_eq!(answer["content"][1]["mimeType"], "image/jpeg");
    assert_eq!(test.call("check_infographic_status", json!({ "job_id": job })).await, answer);
    assert!(test.app.jobs.find(job, "budi").is_none());

    // Nobody can act as someone else.
    let act = async |user: Option<&str>, given: Value| {
        let (mut mine, its) = tokio::io::duplex(1 << 21);
        let (from, to) = tokio::io::split(its);
        tokio::spawn(serve(Arc::new(Answers::of(&test.url, user.map(str::to_owned)).unwrap()), BufReader::new(from), to));
        let message = json!({ "id": 1, "method": "tools/call", "params": { "name": "check_infographic_status", "arguments": given } });
        mine.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(mine).read_line(&mut line).await.unwrap();
        !line.contains("Job not found")
    };
    let given = json!({ "job_id": job, "user_token": "ani" });
    assert!(act(None, given.clone()).await && act(Some("ani"), json!({ "job_id": job, "user_token": "budi" })).await);
    assert!(!act(Some("budi"), given.clone()).await && !act(Some(""), given.clone()).await);
    assert!(!act(Some("budi"), json!({ "inputSchema": given })).await);

    // It is there, so the user is asked.
    assert_eq!(asked(&test.call("generate_infographic", video.clone()).await)["resubmit"]["param"], "regenerate");
    let again = |new: bool| json!({ "video_url": VIDEO, "regenerate": new });
    let answer = test.call("generate_infographic", again(false)).await;
    assert!(text(&answer).contains("completed") && test.fake.drawings.lock().len() == 1, "{answer}");
    let (one, two) = tokio::join!(test.call("generate_infographic", again(true)), test.call("generate_infographic", again(true)));
    assert!(text(&one).contains("completed") && one == two, "{one}");
    assert_eq!(test.fake.drawings.lock().len(), 2);
    test.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_waits_until_someone_signs_in_again() {
    let Some(test) = Test::start().await else { return };
    test.sync("ani").await;
    let mut events = test.client.get(format!("{}/auth-events?user_token=ani", test.url)).send().await.unwrap();
    let mut other = test.client.get(format!("{}/auth-events?user_token=budi", test.url)).send().await.unwrap();
    assert_eq!(events.chunk().await.unwrap().unwrap(), "data: {\"type\":\"connected\",\"user_token\":\"ani\"}\n\n");
    other.chunk().await.unwrap();
    // The notebook is known, and Google forgets them while it draws.
    assert!(text(&test.call("generate_summary", json!({ "url": VIDEO })).await).contains("Summary"));
    *test.fake.drawings.lock() = vec![(id(3, 0), 1000)];
    let start = async { test.call("generate_infographic", json!({ "video_url": VIDEO })).await };
    let out = async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        *test.fake.is_out.lock() = true;
        assert_eq!(events.chunk().await.unwrap().unwrap(), "data: {\"type\":\"reauth\",\"user_token\":\"ani\"}\n\n");
        *test.fake.is_out.lock() = false;
        test.fake.drawings.lock()[0].1 = 1;
        test.sync("ani").await;
    };
    let (answer, ()) = tokio::join!(start, out);
    let mut answer = answer;
    if text(&answer).contains("processing") {
        let about: Value = serde_json::from_str(text(&answer)).unwrap();
        answer = test.call("check_infographic_status", json!({ "job_id": about["job_id"] })).await;
    }
    assert!(text(&answer).contains("completed"), "{answer}");
    assert!(tokio::time::timeout(Duration::from_millis(100), other.chunk()).await.is_err(), "others hear nothing");

    *test.fake.is_out.lock() = true;
    assert_eq!(asked(&test.call("list_notebooks", json!({})).await)["kind"], "reauth_required");
    test.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_sites_stay_out() {
    let app = App {
        people: People::new(vec![]),
        work: Arc::new(Work { google: Google::new("http://127.0.0.1:9"), pictures: "x".into(), settle: Duration::ZERO, look: Duration::ZERO }),
        jobs: Arc::new(Jobs::new("/nowhere".into())),
        public: "https://notes.example.com".into(),
        calls: Semaphore::new(1),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(Arc::new(app), true)).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();
    let ask = async |host: Option<&str>, origin: Option<&str>| {
        let mut request = client.post(format!("{url}/mcp")).json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
        if let Some(host) = host {
            request = request.header("host", host);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.send().await.unwrap()
    };
    assert_eq!(ask(None, None).await.json::<Value>().await.unwrap(), json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
    assert_eq!(ask(Some("notes.example.com"), Some("https://notes.example.com")).await.status(), StatusCode::OK);
    let extension = ask(None, Some("chrome-extension://abc")).await;
    assert_eq!(extension.headers()["access-control-allow-origin"], "chrome-extension://abc");
    for (host, origin) in [(Some("evil.com:3001"), None), (Some("evil.com"), Some("http://evil.com")), (None, Some("https://evil.com")), (None, Some("null"))] {
        assert_eq!(ask(host, origin).await.status(), StatusCode::FORBIDDEN, "{host:?} {origin:?}");
    }
    let token = client.get(format!("{url}/register")).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(token["user_token"].as_str().unwrap().len(), 37);

    // Another process passes messages on.
    let (mine, its) = tokio::io::duplex(1 << 16);
    let (output, mut input) = tokio::io::split(mine);
    let (from, to) = tokio::io::split(its);
    let piped = tokio::spawn(serve(Arc::new(Answers::of(&url, None).unwrap()), BufReader::new(from), to));
    input.write_all(b"nonsense\n{\"method\":\"notifications/initialized\"}\n{\"id\":\"a\",\"method\":\"tools/list\"}\n").await.unwrap();
    let mut output = BufReader::new(output).lines();
    let answer: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!((&answer["id"], answer["result"]["tools"].as_array().unwrap().len()), (&json!("a"), 7));
    let view = json!({ "id": 2, "method": "resources/read", "params": { "uri": "ui://infographic/view.html" } });
    input.write_all(format!("{view}\n").as_bytes()).await.unwrap();
    let answer: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(answer["result"]["contents"][0]["mimeType"], "text/html;profile=mcp-app");
    piped.abort();
    let gone = Answers::of("http://127.0.0.1:9", None).unwrap();
    drop((input, output));
    let (mut mine, its) = tokio::io::duplex(1 << 16);
    let (from, to) = tokio::io::split(its);
    tokio::spawn(serve(Arc::new(gone), BufReader::new(from), to));
    mine.write_all(b"{\"id\":1,\"method\":\"ping\"}\n").await.unwrap();
    let mut line = String::new();
    BufReader::new(mine).read_line(&mut line).await.unwrap();
    assert!(line.contains("is not running"), "{line}");
}

#[test]
fn what_is_told_can_be_read() {
    let _: Json<Value> = Json(serde_json::from_str(include_str!("../assets/tools.json")).unwrap());
}
