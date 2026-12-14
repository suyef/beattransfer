use crate::App;
use base64::Engine;
use regex::Regex;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub struct Provider {
    pub env: &'static str,
    pub authorize: &'static str,
    pub token: &'static str,
    pub api: &'static str,
    pub scope: &'static str,
}

pub fn definition(p: &str) -> &'static Provider {
    static SPOTIFY: Provider = Provider {
        env: "SPOTIFY",
        authorize: "https://accounts.spotify.com/authorize",
        token: "https://accounts.spotify.com/api/token",
        api: "https://api.spotify.com/v1/",
        scope: "playlist-read-private playlist-read-collaborative user-read-private",
    };
    static YOUTUBE: Provider = Provider {
        env: "GOOGLE",
        authorize: "https://accounts.google.com/o/oauth2/v2/auth",
        token: "https://oauth2.googleapis.com/token",
        api: "https://www.googleapis.com/youtube/v3/",
        scope: "https://www.googleapis.com/auth/youtube.force-ssl",
    };
    if p == "spotify" { &SPOTIFY } else { &YOUTUBE }
}

/// An error the user may see. `wait` (ms) > 0 means retry automatically after it;
/// `known` false means an unexpected failure whose detail stays private.
#[derive(Debug, Clone)]
pub struct Problem {
    pub message: String,
    pub status: u16,
    pub reason: String,
    pub wait: i64,
    pub known: bool,
}

impl Problem {
    pub fn new(message: impl Into<String>, status: u16) -> Problem {
        Problem {
            message: message.into(),
            status,
            reason: String::new(),
            wait: 0,
            known: true,
        }
    }
    pub fn retry(message: &str, status: u16, reason: &str, wait: i64) -> Problem {
        Problem {
            reason: reason.into(),
            wait,
            ..Problem::new(message, status)
        }
    }
    pub fn unexpected() -> Problem {
        Problem {
            known: false,
            ..Problem::new("", 500)
        }
    }
}

impl From<rusqlite::Error> for Problem {
    fn from(_: rusqlite::Error) -> Problem {
        Problem::unexpected()
    }
}

/// Milliseconds since the epoch; tests may shift it.
pub static CLOCK_SHIFT: AtomicI64 = AtomicI64::new(0);
pub fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond() + CLOCK_SHIFT.load(Ordering::Relaxed)
}

/// Milliseconds until the next 00:01 in Los Angeles, when YouTube quotas reset.
fn quota_reset() -> i64 {
    let tz = jiff::tz::TimeZone::get("America/Los_Angeles").expect("bundled tz");
    let t = now();
    let mut at = (t + 59_999).div_euclid(60_000) * 60_000 + 60_000;
    loop {
        let z = jiff::Timestamp::from_millisecond(at).unwrap().to_zoned(tz.clone());
        if (z.hour(), z.minute()) == (0, 1) {
            return at - t;
        }
        at += 60_000;
    }
}

pub struct Request {
    pub post: bool,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<String>,
}
pub struct Response {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}
pub type Fetched<'a> = Pin<Box<dyn Future<Output = Option<Response>> + Send + 'a>>;

/// The outbound HTTP client; `None` means the service could not be reached.
pub trait Http: Send + Sync {
    fn send(&self, r: Request) -> Fetched<'_>;
}

impl Http for reqwest::Client {
    fn send(&self, r: Request) -> Fetched<'_> {
        Box::pin(async move {
            let mut b = if r.post { self.post(&r.url) } else { self.get(&r.url) };
            for (k, v) in r.headers {
                b = b.header(k, v);
            }
            if let Some(body) = r.body {
                b = b.body(body);
            }
            let res = b.timeout(std::time::Duration::from_secs(30)).send().await.ok()?;
            let status = res.status().as_u16();
            let retry_after = res.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(String::from);
            let body = res.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
            Some(Response { status, retry_after, body })
        })
    }
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

async fn request(http: &dyn Http, r: Request, service: &str) -> Result<Value, Problem> {
    let Some(res) = http.send(r).await else {
        return Err(Problem::retry(
            "The service could not be reached. Progress is saved.",
            503,
            "network",
            60_000,
        ));
    };
    let ok = (200..300).contains(&res.status);
    let data: Value = match serde_json::from_slice(&res.body) {
        Ok(v) => v,
        Err(_) if ok => {
            return Err(Problem::retry(
                "The service returned an incomplete response. Progress is saved.",
                503,
                "network",
                60_000,
            ));
        }
        Err(_) => json!({}),
    };
    if ok {
        return Ok(data);
    }
    let e = &data["error"];
    let reason = [&e["errors"][0]["reason"], &e["status"], e]
        .into_iter()
        .find_map(text)
        .unwrap_or("")
        .to_string();
    if ["quotaExceeded", "dailyLimitExceeded"].contains(&reason.as_str()) {
        return Err(Problem::retry(
            "YouTube’s daily quota is used up. The transfer will resume after the reset.",
            429,
            &reason,
            quota_reset(),
        ));
    }
    if res.status == 429 || ["rateLimitExceeded", "userRateLimitExceeded"].contains(&reason.as_str()) {
        let after = res
            .retry_after
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| *v != 0.0)
            .unwrap_or(60.0);
        return Err(Problem::retry(
            "The service is limiting requests. The transfer will retry automatically.",
            429,
            &reason,
            (after.max(5.0) * 1000.0) as i64,
        ));
    }
    if res.status >= 500 {
        return Err(Problem::retry("The service is temporarily unavailable.", 503, &reason, 60_000));
    }
    let message = text(&e["message"])
        .or(text(&data["error_description"]))
        .unwrap_or("The service declined this request.");
    Err(Problem {
        reason,
        ..Problem::new(format!("{service} — {message}"), res.status)
    })
}

pub struct Config {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

#[derive(Clone)]
pub struct Account {
    pub identity: String,
    pub name: Option<String>,
    pub access: String,
    pub refresh: String,
    pub expires: i64,
    pub profile_id: Option<String>,
}

/// Query strings are JSON objects, as in the Node version: `{"limit": 50, "mine": true}`.
fn query_pairs(q: &Value) -> Vec<(String, String)> {
    q.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), String::from)))
        .collect()
}

/// A browser session's view of both providers.
pub struct Services {
    pub app: Arc<App>,
    pub session: String,
}

impl Services {
    pub fn config(&self, p: &str) -> Result<Config, Problem> {
        let local = self.app.db.get(
            "SELECT client_id,client_secret FROM app_keys WHERE session=? AND provider=?",
            (&self.session, p),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        let env = |k: &str| std::env::var(format!("{}_{k}", definition(p).env)).unwrap_or_default();
        let (client_id, client_secret) = match local {
            Some((i, s)) => (i, s),
            None => (env("CLIENT_ID"), env("CLIENT_SECRET")),
        };
        Ok(Config {
            client_id,
            client_secret,
            redirect_uri: format!("{}/auth/{p}/callback", self.app.origin),
        })
    }

    pub fn configured(&self, p: &str) -> Result<bool, Problem> {
        let c = self.config(p)?;
        Ok(!c.client_id.is_empty() && !c.client_secret.is_empty())
    }

    pub fn account(&self, p: &str) -> Result<Option<Account>, Problem> {
        self.app.db.get(
            "SELECT identity,name,access,refresh,expires,profile_id FROM accounts WHERE session=? AND provider=?",
            (&self.session, p),
            |r| {
                Ok(Account {
                    identity: r.get(0)?,
                    name: r.get(1)?,
                    access: r.get(2)?,
                    refresh: r.get(3)?,
                    expires: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    profile_id: r.get(5)?,
                })
            },
        )
    }

    pub fn authorize(&self, p: &str, state: &str) -> Result<String, Problem> {
        if !self.configured(p)? {
            return Err(Problem::new("Configure the OAuth app before connecting this service.", 503));
        }
        let c = self.config(p)?;
        let mut url = url::Url::parse(definition(p).authorize).unwrap();
        let extra: &[(&str, &str)] = if p == "youtube" {
            &[("access_type", "offline"), ("prompt", "consent select_account")]
        } else {
            &[("show_dialog", "true")]
        };
        url.query_pairs_mut()
            .extend_pairs([
                ("client_id", c.client_id.as_str()),
                ("redirect_uri", &c.redirect_uri),
                ("response_type", "code"),
                ("scope", definition(p).scope),
                ("state", state),
            ])
            .extend_pairs(extra);
        Ok(url.into())
    }

    async fn exchange(&self, p: &str, fields: &[(&str, &str)]) -> Result<Value, Problem> {
        let c = self.config(p)?;
        let mut headers = vec![("content-type", "application/x-www-form-urlencoded;charset=UTF-8".to_string())];
        let mut pairs: Vec<(&str, &str)> = fields.to_vec();
        if p == "spotify" {
            let basic = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", c.client_id, c.client_secret));
            headers.push(("authorization", format!("Basic {basic}")));
        } else {
            pairs.extend([("client_id", c.client_id.as_str()), ("client_secret", &c.client_secret)]);
        }
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
        let r = Request {
            post: true,
            url: definition(p).token.into(),
            headers,
            body: Some(body),
        };
        request(&*self.app.http, r, p).await
    }

    async fn call(&self, p: &str, path: &str, query: &Value, token: &str, body: Option<&Value>) -> Result<Value, Problem> {
        let mut url = url::Url::parse(definition(p).api)
            .unwrap()
            .join(path)
            .map_err(|_| Problem::unexpected())?;
        let pairs = query_pairs(query);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        let mut headers = vec![("authorization", format!("Bearer {token}"))];
        if body.is_some() {
            headers.push(("content-type", "application/json".into()));
        }
        let r = Request {
            post: body.is_some(),
            url: url.into(),
            headers,
            body: body.map(Value::to_string),
        };
        request(&*self.app.http, r, p).await
    }

    pub async fn connect(&self, p: &str, code: &str) -> Result<(), Problem> {
        let redirect = self.config(p)?.redirect_uri;
        let tokens = self
            .exchange(
                p,
                &[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &redirect)],
            )
            .await?;
        let access = tokens["access_token"].as_str().unwrap_or_default();
        let me = if p == "spotify" {
            self.call(p, "me", &json!({}), access, None).await?
        } else {
            self.call(p, "channels", &json!({"part": "snippet", "mine": "true"}), access, None)
                .await?["items"][0]
                .take()
        };
        let Some(id) = text(&me["id"]) else {
            return Err(Problem::new(
                "Create a YouTube channel for this Google account, then reconnect.",
                400,
            ));
        };
        let identity = text(&me["account_id"]).unwrap_or(id);
        let current = self.account(p)?;
        let refresh = match (text(&tokens["refresh_token"]), current) {
            (Some(r), _) => r.to_string(),
            (None, Some(a)) if a.identity == identity && !a.refresh.is_empty() => a.refresh,
            _ => return Err(Problem::new("Reconnect and grant offline access to continue.", 400)),
        };
        let name = [&me["display_name"], &me["snippet"]["title"]]
            .into_iter()
            .find_map(text)
            .unwrap_or(id);
        self.app.db.run(
            "INSERT OR REPLACE INTO accounts VALUES (?,?,?,?,?,?,?,?)",
            (&self.session, p, identity, name, access, refresh, expiry(&tokens), id),
        )?;
        Ok(())
    }

    /// Exchanges the refresh token once per account, however many callers need it.
    async fn refresh(&self, p: &str, stale: &Account) -> Result<String, Problem> {
        let key = format!("{}/{p}/{}", self.session, stale.identity);
        let lock = self.app.refreshes.lock().unwrap().entry(key).or_default().clone();
        let _held = lock.lock().await;
        let a = self
            .account(p)?
            .filter(|a| a.identity == stale.identity)
            .unwrap_or_else(|| stale.clone());
        if a.access != stale.access {
            return Ok(a.access); // another caller refreshed it while we waited
        }
        let t = match self
            .exchange(p, &[("grant_type", "refresh_token"), ("refresh_token", &a.refresh)])
            .await
        {
            Err(e) if e.reason == "invalid_grant" => {
                return Err(Problem::new(
                    "Your authorization expired. Reconnect the same account, then resume.",
                    401,
                ));
            }
            r => r?,
        };
        let access = t["access_token"].as_str().unwrap_or_default().to_string();
        self.app.db.run(
            "UPDATE accounts SET access=?,refresh=?,expires=? WHERE session=? AND provider=? AND identity=?",
            (
                &access,
                text(&t["refresh_token"]).unwrap_or(&a.refresh),
                expiry(&t),
                &self.session,
                p,
                &a.identity,
            ),
        )?;
        Ok(access)
    }

    pub async fn api(&self, p: &str, path: &str, query: Value, body: Option<Value>) -> Result<Value, Problem> {
        let Some(a) = self.account(p)? else {
            let name = if p == "spotify" { "Spotify" } else { "YouTube Music" };
            return Err(Problem::new(format!("Reconnect {name} to continue."), 401));
        };
        let token = if a.expires < now() + 30_000 {
            self.refresh(p, &a).await?
        } else {
            a.access.clone()
        };
        match self.call(p, path, &query, &token, body.as_ref()).await {
            Err(e) if e.status == 401 => {
                let fresh = Account { access: token, ..a };
                let token = self.refresh(p, &fresh).await?;
                self.call(p, path, &query, &token, body.as_ref()).await
            }
            r => r,
        }
    }
}

fn expiry(tokens: &Value) -> i64 {
    now() + tokens["expires_in"].as_f64().map_or(0, |s| (s * 1000.0) as i64)
}

/// Lowercase letter/number words with accents and HTML entities removed.
fn words(value: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+").unwrap());
    let plain = value.replace("&amp;", "&").replace("&#39;", " ").replace("&quot;", " ");
    let folded: String = plain.nfkd().filter(|c| !is_combining_mark(*c)).collect::<String>().to_lowercase();
    WORD.find_iter(&folded).map(|m| m.as_str().to_string()).collect()
}

/// The fraction of `tokens` found in `available`.
fn coverage(tokens: &[String], available: &[String]) -> f64 {
    if tokens.is_empty() {
        return 0.0;
    }
    tokens.iter().filter(|t| available.contains(t)).count() as f64 / tokens.len() as f64
}

/// The best YouTube result for a track: the title (≥85% of its words) and one artist
/// (all words) must match, no unrequested version (cover, remix …), Topic channels first.
pub fn match_video(title: &str, artists: &[Value], results: &[Value]) -> Option<String> {
    const VERSIONS: [&str; 8] = ["cover", "karaoke", "remix", "live", "instrumental", "slowed", "sped", "nightcore"];
    let title = words(title);
    let artists: Vec<Vec<String>> = artists.iter().map(|a| words(a.as_str().unwrap_or_default())).collect();
    let (mut best, mut highest) = (None, 0.0);
    for hit in results {
        let name = words(hit["snippet"]["title"].as_str().unwrap_or_default());
        let channel = words(hit["snippet"]["channelTitle"].as_str().unwrap_or_default());
        let Some(video) = text(&hit["id"]["videoId"]) else { continue };
        let title_cover = coverage(&title, &name);
        if title_cover < 0.85 {
            continue;
        }
        let both = [name.as_slice(), &channel].concat();
        if !artists.iter().any(|a| coverage(a, &both) == 1.0) {
            continue;
        }
        let has = |ws: &[String], v: &str| ws.iter().any(|w| w == v);
        if VERSIONS
            .iter()
            .any(|v| has(&name, v) && !has(&title, v) && !artists.iter().any(|a| has(a, v)))
        {
            continue;
        }
        let score = title_cover + if has(&channel, "topic") { 0.5 } else { 0.0 } + if has(&name, "official") { 0.2 } else { 0.0 };
        if score > highest {
            highest = score;
            best = Some(video.to_string());
        }
    }
    best
}
