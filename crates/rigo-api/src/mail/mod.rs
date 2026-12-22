//! Sends email from the queue in the database, through a service that an admin
//! chose or that the environment names. The Node API puts mail there as well.

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use aws_lc_rs::hmac::{HMAC_SHA256, Key, sign, verify};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use lettre::{
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, MultiPart, SinglePart},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};
use reqwest::{Client, Response, Url};
use serde_json::{Value, json};
use tokio::{sync::Notify, task::JoinSet, time::timeout};
use uuid::Uuid;

use crate::{
    Shared,
    db::json as jsonb,
    http::Failure,
    limits::{MAIL_BATCH, MAIL_TIMEOUT, MAX_MAIL_ANSWER},
    params,
};

const POLL: Duration = Duration::from_secs(5);
/// How long an admin has to allow the use of a Gmail account, in seconds.
const CONSENT: i64 = 15 * 60;
const SCOPE: &str = "https://www.googleapis.com/auth/gmail.send";

/// Where mail is sent to: other addresses are for tests.
pub struct Hosts {
    pub resend: String,
    pub token: String,
    pub gmail: String,
}

impl Default for Hosts {
    fn default() -> Self {
        Self {
            resend: "https://api.resend.com".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            gmail: "https://gmail.googleapis.com".into(),
        }
    }
}

pub struct Mail {
    client: Client,
    hosts: Hosts,
    /// Of the environment. Unless an admin chose a service, this one is used.
    service: Option<Service>,
    from: String,
    /// The id and the secret of this installation at Google.
    google: Option<(String, String)>,
    /// Addresses of the API and of the website.
    pub api: String,
    pub site: String,
    secret: Vec<u8>,
    new: Notify,
}

#[derive(Clone)]
pub enum Service {
    Smtp { host: String, port: u16, wrapped: bool, user: String, password: String },
    Resend { key: String },
    Google { id: String, secret: String, refresh: String },
}

/// A service, and who its mail is from.
struct Sender {
    service: Service,
    from: String,
}

struct Letter<'a> {
    from: &'a str,
    to: &'a str,
    subject: &'a str,
    html: &'a str,
    text: Option<&'a str>,
}

/// Well-known services: the server, its port, and whether it speaks TLS from the
/// start. From nodemailer (MIT-0).
static SERVERS: LazyLock<HashMap<String, (String, u16, bool)>> = LazyLock::new(|| {
    let list: HashMap<String, Value> = serde_json::from_str(include_str!("services.json")).expect("a list");
    let server = |server: Value| {
        (server[0].as_str().unwrap_or_default().to_owned(), server[1].as_u64().unwrap_or(587) as u16, server[2] == true)
    };
    list.into_iter().map(|(name, value)| (name, server(value))).collect()
});

impl Service {
    /// With a well-known service, or a server and its port.
    fn smtp(service: &str, host: &str, port: Option<u16>, user: &str, password: &str) -> Option<Self> {
        let (host, port, wrapped) = if service.is_empty() {
            let port = port.unwrap_or(587);
            (host.to_owned(), port, port == 465)
        } else {
            let known = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
            let name: String = service.chars().filter(known).collect();
            SERVERS.get(&name.to_ascii_lowercase())?.clone()
        };
        if host.is_empty() || user.is_empty() || password.is_empty() {
            return None;
        }
        Some(Self::Smtp { host, port, wrapped, user: user.into(), password: password.into() })
    }

    /// What `EMAIL_PROVIDER` says, or the first that is set up.
    pub fn from_env() -> Option<Self> {
        let get = |name: &str| std::env::var(name).unwrap_or_default();
        let resend = || Some(get("RESEND_API_KEY")).filter(|key| !key.is_empty()).map(|key| Self::Resend { key });
        let smtp = || {
            let port = get("SMTP_PORT").parse().ok();
            Self::smtp(&get("EMAIL_SERVICE"), &get("SMTP_HOST"), port, &get("SMTP_USER"), &get("SMTP_PASS"))
        };
        let google = || {
            let [id, secret, refresh] =
                ["GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET", "GOOGLE_REFRESH_TOKEN"].map(get);
            let given = [&id, &secret, &refresh].iter().all(|value| !value.is_empty());
            given.then_some(Self::Google { id, secret, refresh })
        };
        match get("EMAIL_PROVIDER").to_lowercase().as_str() {
            "smtp" => smtp(),
            "resend" => resend(),
            "google" => google(),
            name => {
                if !["", "auto"].contains(&name) {
                    tracing::warn!("EMAIL_PROVIDER is {name:?}, which is unknown");
                }
                resend().or_else(smtp).or_else(google)
            }
        }
    }

    /// As an admin entered it.
    fn read(kind: &str, given: &Value) -> Option<Self> {
        let get = |name: &str| given[name].as_str().unwrap_or_default().to_owned();
        match kind {
            "smtp" => {
                let port = &given["port"];
                let port = port.as_f64().map(|port| port as u16).or_else(|| port.as_str()?.parse().ok());
                Self::smtp(&get("service"), &get("host"), port, &get("user"), &get("pass"))
            }
            "resend" => Some(Self::Resend { key: get("apiKey") }),
            "google" => {
                Some(Self::Google { id: get("clientId"), secret: get("clientSecret"), refresh: get("refreshToken") })
            }
            _ => None,
        }
    }
}

/// `Name <address>`, where the name may have any characters.
pub fn mailbox(text: &str) -> Result<Mailbox, String> {
    let text = text.trim();
    let (name, address) = match text.strip_suffix('>').and_then(|text| text.rsplit_once('<')) {
        Some((name, address)) => (Some(name.trim().trim_matches('"')).filter(|name| !name.is_empty()), address),
        None => (None, text),
    };
    let address = address.trim().parse::<Address>().map_err(|error| format!("{address}: {error}"))?;
    Ok(Mailbox::new(name.map(str::to_owned), address))
}

impl Letter<'_> {
    fn build(&self) -> Result<Message, String> {
        let letter = Message::builder().from(mailbox(self.from)?).to(mailbox(self.to)?).subject(self.subject);
        let html = self.html.to_owned();
        let letter = match self.text {
            Some(text) => letter.multipart(MultiPart::alternative_plain_html(text.to_owned(), html)),
            None => letter.singlepart(SinglePart::html(html)),
        };
        letter.map_err(|error| error.to_string())
    }
}

/// The start of an answer, or why it is an error.
async fn read(mut response: Response, who: &str) -> Result<Value, String> {
    let status = response.status();
    let mut body = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|error| format!("{who}: {error}"))? {
        let room = MAX_MAIL_ANSWER - body.len();
        body.extend_from_slice(&part[..part.len().min(room)]);
        if body.len() == MAX_MAIL_ANSWER {
            break;
        }
    }
    if !status.is_success() {
        let reason: String = String::from_utf8_lossy(&body).chars().take(1000).collect();
        return Err(format!("{who} answered {}: {reason}", status.as_u16()));
    }
    Ok(serde_json::from_slice(&body).unwrap_or_default())
}

fn transport(service: &Service) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let Service::Smtp { host, port, wrapped, user, password } = service else { return Err("not SMTP".into()) };
    let tls = TlsParameters::new(host.clone()).map_err(|error| error.to_string())?;
    // As before: a server of one's own may not have TLS.
    let tls = if *wrapped { Tls::Wrapper(tls) } else { Tls::Opportunistic(tls) };
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host).port(*port).tls(tls);
    let credentials = Credentials::new(user.clone(), password.clone());
    Ok(transport.credentials(credentials).timeout(Some(MAIL_TIMEOUT / 2)).build())
}

impl Mail {
    pub fn new(
        hosts: Hosts,
        service: Option<Service>,
        google: Option<(String, String)>,
        [from, api, site]: [String; 3],
        secret: &str,
    ) -> Result<Self, reqwest::Error> {
        let client = Client::builder().timeout(MAIL_TIMEOUT / 2).build()?;
        let secret = secret.as_bytes().to_vec();
        Ok(Self { client, hosts, service, from, google, api, site, secret, new: Notify::new() })
    }

    async fn access(&self, id: &str, secret: &str, refresh: &str) -> Result<String, String> {
        let form = [
            ("client_id", id), ("client_secret", secret), ("refresh_token", refresh), ("grant_type", "refresh_token"),
        ];
        let answer = self.client.post(&self.hosts.token).form(&form).send().await;
        let answer = read(answer.map_err(|error| format!("Google: {error}"))?, "Google").await?;
        answer["access_token"].as_str().map(str::to_owned).ok_or_else(|| "Google gave no token".into())
    }

    async fn send(&self, service: &Service, letter: &Letter<'_>) -> Result<(), String> {
        match service {
            Service::Smtp { .. } => {
                transport(service)?.send(letter.build()?).await.map_err(|error| format!("{error}"))?;
            }
            Service::Resend { key } => {
                let body = json!({
                    "from": letter.from, "to": [letter.to], "subject": letter.subject, "html": letter.html,
                    "text": letter.text,
                });
                let request = self.client.post(format!("{}/emails", self.hosts.resend)).bearer_auth(key).json(&body);
                read(request.send().await.map_err(|error| format!("Resend: {error}"))?, "Resend").await?;
            }
            Service::Google { id, secret, refresh } => {
                let raw = URL_SAFE_NO_PAD.encode(letter.build()?.formatted());
                let token = self.access(id, secret, refresh).await?;
                let url = format!("{}/gmail/v1/users/me/messages/send", self.hosts.gmail);
                let request = self.client.post(url).bearer_auth(token).json(&json!({ "raw": raw }));
                read(request.send().await.map_err(|error| format!("Gmail: {error}"))?, "Gmail").await?;
            }
        }
        Ok(())
    }

    /// Whether a service takes what it is given.
    async fn works(&self, service: &Service) -> bool {
        let result = match service {
            Service::Smtp { .. } => match transport(service) {
                Ok(transport) => transport.test_connection().await.map_err(|error| error.to_string()),
                Err(error) => Err(error),
            },
            Service::Resend { key } => {
                let request = self.client.get(format!("{}/domains", self.hosts.resend)).bearer_auth(key);
                Ok(request.send().await.is_ok_and(|response| response.status().is_success()))
            }
            Service::Google { id, secret, refresh } => self.access(id, secret, refresh).await.map(|_| true),
        };
        result.unwrap_or_else(|error| {
            tracing::warn!("mail cannot be sent: {error}");
            false
        })
    }

    /// Where an admin allows the use of a Gmail account.
    pub fn consent(&self, admin: Uuid) -> Option<String> {
        let (id, _) = self.google.as_ref()?;
        let state = format!("{admin}.{}", Utc::now().timestamp() + CONSENT);
        let sum = sign(&self.key(), state.as_bytes());
        let state = format!("{state}.{}", hex::encode(sum));
        let query = [
            ("client_id", id.as_str()), ("redirect_uri", &self.callback()), ("response_type", "code"),
            ("scope", SCOPE), ("access_type", "offline"),
            // Otherwise there is a refresh token only the first time.
            ("prompt", "consent"),
            ("state", &state),
        ];
        Url::parse_with_params("https://accounts.google.com/o/oauth2/v2/auth", query).ok().map(Into::into)
    }

    fn key(&self) -> Key {
        Key::new(HMAC_SHA256, &self.secret)
    }

    fn callback(&self) -> String {
        format!("{}/admin/email/google/callback", self.api)
    }

    /// The admin who was sent to Google with this.
    pub fn who_asked(&self, state: &str) -> Option<Uuid> {
        let (state, sum) = state.rsplit_once('.')?;
        verify(&self.key(), state.as_bytes(), &hex::decode(sum).ok()?).ok()?;
        let (admin, until) = state.split_once('.')?;
        (until.parse::<i64>().ok()? > Utc::now().timestamp()).then_some(admin.parse().ok()?)
    }

    /// Exchanges what Google sent the admin back with. Gives the address, and
    /// what to keep.
    pub async fn connect(&self, code: &str) -> Result<(String, Value), Failure> {
        let Some((id, secret)) = &self.google else {
            let reason = "Google OAuth not configured (missing GOOGLE_CLIENT_ID or GOOGLE_CLIENT_SECRET)";
            return crate::http::fail(500, reason);
        };
        let callback = self.callback();
        let form = [
            ("code", code), ("client_id", id), ("client_secret", secret), ("redirect_uri", &callback),
            ("grant_type", "authorization_code"),
        ];
        let answer = self.client.post(&self.hosts.token).form(&form).send().await?;
        let answer = match read(answer, "Google").await {
            Ok(answer) => answer,
            Err(error) => return crate::http::fail(502, &format!("Token exchange failed: {error}")),
        };
        let Some(refresh) = answer["refresh_token"].as_str() else {
            let reason = "No refresh token received — try revoking app access at \
                          https://myaccount.google.com/permissions and reconnecting";
            return crate::http::fail(400, reason);
        };
        let request = self.client.get(format!("{}/gmail/v1/users/me/profile", self.hosts.gmail));
        let request = request.bearer_auth(answer["access_token"].as_str().unwrap_or_default());
        let profile = read(request.send().await?, "Gmail").await.unwrap_or_default();
        let address = profile["emailAddress"].as_str().unwrap_or_default().to_owned();
        let kept = json!({ "clientId": id, "clientSecret": secret, "refreshToken": refresh, "emailUser": address });
        Ok((address, kept))
    }
}

/// The service an admin chose, or that of the environment. Read each time, so
/// that a change counts at once, for all servers.
async fn sender(app: &Shared) -> Result<Option<Sender>, Failure> {
    const QUERY: &str = "
        SELECT provider, from_address, pgp_sym_decrypt(credentials_encrypted, $1) AS credentials
        FROM email_config WHERE is_active LIMIT 1";
    if let Some(row) = app.db.one(QUERY, params![&app.vault.passphrase]).await? {
        let given = serde_json::from_str(row["credentials"].as_str().unwrap_or_default()).unwrap_or_default();
        if let Some(service) = Service::read(row["provider"].as_str().unwrap_or_default(), &given) {
            return Ok(Some(Sender { service, from: row["from_address"].as_str().unwrap_or_default().into() }));
        }
        tracing::warn!("the mail service that an admin chose is not complete");
    }
    Ok(app.mail.service.clone().map(|service| Sender { service, from: app.mail.from.clone() }))
}

/// Whether mail can be sent. `None` when there is no service.
pub async fn check(app: &Shared) -> Result<Option<bool>, Failure> {
    let Some(sender) = sender(app).await? else { return Ok(None) };
    Ok(Some(timeout(MAIL_TIMEOUT, app.mail.works(&sender.service)).await.unwrap_or(false)))
}

/// Puts mail in the queue.
pub async fn enqueue(
    app: &Shared,
    to: &str,
    subject: &str,
    html: &str,
    template: Option<(&str, Value)>,
) -> Result<(), Failure> {
    const QUERY: &str = "
        INSERT INTO email_queue (to_address, subject, html, template, template_data) VALUES ($1, $2, $3, $4, $5)";
    let (template, given) = template.unzip();
    app.db.all(QUERY, params![to, subject, html, template, given.as_ref().map(jsonb)]).await?;
    app.mail.new.notify_one();
    Ok(())
}

/// Sends what is in the queue, until it is stopped. Several servers can do this
/// at once.
pub async fn work(app: Shared) {
    match sender(&app).await {
        Ok(None) if app.production => tracing::error!("no mail service is set up, so NO email is sent"),
        Ok(None) => tracing::warn!("no mail service is set up, so email is only logged"),
        _ => {}
    }
    loop {
        match send_some(&app).await {
            // There may be more.
            Ok(MAIL_BATCH) => continue,
            Ok(_) => {}
            Err(Failure::Internal(error)) => tracing::error!("the queue of mail cannot be read: {error}"),
            Err(_) => {}
        }
        let _ = timeout(POLL, app.mail.new.notified()).await;
    }
}

/// How many were tried.
async fn send_some(app: &Shared) -> Result<i32, Failure> {
    // A server that stopped halfway leaves some that are being sent.
    const QUERY: &str = "
        UPDATE email_queue SET status = 'processing', updated_at = now() WHERE id IN (
          SELECT id FROM email_queue
          WHERE next_retry_at <= now() AND attempts < max_attempts AND (status IN ('pending', 'failed')
            OR status = 'processing' AND updated_at < now() - interval '5 minutes')
          ORDER BY next_retry_at FOR UPDATE SKIP LOCKED LIMIT $1
        ) RETURNING id, to_address, subject, html, text_body, from_address, attempts + 1 AS attempt, max_attempts";
    let letters = app.db.all(QUERY, params![MAIL_BATCH]).await?;
    if letters.is_empty() {
        return Ok(0);
    }
    let count = letters.len() as i32;
    let sender = std::sync::Arc::new(sender(app).await?);
    let mut tasks = JoinSet::new();
    for letter in letters {
        let (app, sender) = (app.clone(), sender.clone());
        tasks.spawn(async move {
            if let Err(Failure::Internal(error)) = send_one(&app, sender.as_ref().as_ref(), &letter).await {
                tracing::error!("what became of a letter was not saved: {error}");
            }
        });
    }
    tasks.join_all().await;
    Ok(count)
}

async fn send_one(app: &Shared, sender: Option<&Sender>, row: &Value) -> Result<(), Failure> {
    let field = |name: &str| row[name].as_str().unwrap_or_default();
    let (id, to, subject) = (field("id"), field("to_address"), field("subject"));
    let attempt = row["attempt"].as_i64().unwrap_or(1);
    let result = match sender {
        Some(sender) => {
            let from = row["from_address"].as_str().unwrap_or(&sender.from);
            let letter = Letter { from, to, subject, html: field("html"), text: row["text_body"].as_str() };
            let sent = timeout(MAIL_TIMEOUT, app.mail.send(&sender.service, &letter)).await;
            sent.unwrap_or_else(|_| Err("it took too long".into()))
        }
        None => {
            tracing::info!("email that is not sent, as no service is set up: {subject:?} to {to}");
            Ok(())
        }
    };
    match result {
        Ok(()) => {
            const QUERY: &str = "
                UPDATE email_queue SET status = 'sent', attempts = $2, sent_at = now(), updated_at = now()
                WHERE id = $1";
            app.db.all(QUERY, params![id, attempt]).await?;
        }
        Err(error) => {
            tracing::warn!("email {id} was not sent, attempt {attempt}: {error}");
            // Half a minute, then four times as long after each.
            const QUERY: &str = "
                UPDATE email_queue SET status = CASE WHEN $2::int >= max_attempts THEN 'dead' ELSE 'failed' END,
                  attempts = $2, last_error = $3, next_retry_at = now() + $4 * interval '1 second', updated_at = now()
                WHERE id = $1";
            let wait = 30.0 * 4f64.powi((attempt - 1).clamp(0, 10) as i32);
            app.db.all(QUERY, params![id, attempt, error, wait]).await?;
        }
    }
    Ok(())
}

fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&#039;"),
            c => safe.push(c),
        }
    }
    safe
}

/// Fills in `%NAME%` and the like, once: a value may look like one of them.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut parts = template.split('%');
    let mut text = parts.next().unwrap_or_default().to_owned();
    let mut open = true;
    for part in parts {
        match values.iter().find(|(name, _)| *name == part).filter(|_| open) {
            Some((_, value)) => {
                text.push_str(&escape(value));
                open = false;
            }
            None => {
                if open {
                    text.push('%');
                }
                text.push_str(part);
                open = true;
            }
        }
    }
    text
}

/// Around every letter.
fn page(content: &str) -> String {
    include_str!("layout.html").replacen("%CONTENT%", content, 1)
}

pub async fn invite(app: &Shared, to: &str, workspace: &str, inviter: &str, token: &str) -> Result<(), Failure> {
    let url = format!("{}/invite/{token}", app.mail.site);
    let html = invitation(workspace, inviter, &url);
    let given = json!({ "workspaceName": workspace, "inviterName": inviter, "acceptUrl": url });
    let subject = format!("You're invited to join {workspace} on Doable");
    enqueue(app, to, &subject, &html, Some(("invite", given))).await
}

fn invitation(workspace: &str, inviter: &str, url: &str) -> String {
    page(&fill(include_str!("invite.html"), &[("NAME", workspace), ("WHO", inviter), ("URL", url)]))
}

/// For someone who forgot their password.
pub async fn reset(app: &Shared, to: &str, name: &str, token: &str) -> Result<(), Failure> {
    let url = format!("{}/reset-password?token={token}", app.mail.site);
    let html = page(&fill(include_str!("reset.html"), &[("NAME", name), ("URL", &url)]));
    // The link is not in the data, which admins can see.
    let given = json!({ "userName": name });
    enqueue(app, to, "Reset your Doable password", &html, Some(("password-reset", given))).await
}

pub async fn welcome(app: &Shared, to: &str, name: &str) -> Result<(), Failure> {
    let html = page(&fill(include_str!("welcome.html"), &[("NAME", name), ("URL", &app.mail.site)]));
    enqueue(app, to, "Welcome to Doable!", &html, Some(("welcome", json!({ "userName": name })))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_it_is_from() {
        for (given, shown) in [
            ("a@b.example", "a@b.example"),
            ("Doable <a@b.example>", "Doable <a@b.example>"),
            ("Me (at) <home> <a@b.example>", "\"Me (at) <home>\" <a@b.example>"),
        ] {
            assert_eq!(mailbox(given).unwrap().to_string(), shown);
        }
        assert!(mailbox("Doable").is_err() && mailbox("a@b.example\r\nBcc: c@d.example").is_err());
    }

    #[test]
    fn services_are_known_by_name() {
        let Some(Service::Smtp { host, port, wrapped, .. }) = Service::smtp("Outlook 365", "", None, "u", "p") else {
            panic!("not known")
        };
        assert_eq!((host.as_str(), port, wrapped), ("smtp.office365.com", 587, false));
        assert!(Service::smtp("nobody", "x", None, "u", "p").is_none());
        assert!(matches!(Service::smtp("", "x", Some(465), "u", "p"), Some(Service::Smtp { wrapped: true, .. })));
    }

    #[test]
    fn letters_are_filled_in_once() {
        let letter = invitation("100% %WHO% & <b>", "Ani", "https://x.example/");
        assert!(letter.contains("<strong>100% %WHO% &amp; &lt;b&gt;</strong>") && letter.contains("<strong>Ani</strong>"));
        assert_eq!(letter.matches("https://x.example/").count(), 3);
        assert!(letter.contains("width=\"100%\""));
    }
}
