pub mod providers;
pub mod store;
pub mod transfer;

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use providers::{Http, Problem, Services, now};
use rand::RngCore;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use store::Db;
use transfer::{Job, advance};

const PROVIDERS: [&str; 2] = ["spotify", "youtube"];
const FILES: [(&str, &str, &[u8]); 7] = [
    ("/", "text/html", include_bytes!("../public/index.html")),
    ("/app.js", "text/javascript", include_bytes!("../public/app.js")),
    ("/style.css", "text/css", include_bytes!("../public/style.css")),
    ("/mixtapes.webp", "image/webp", include_bytes!("../public/mixtapes.webp")),
    ("/display.otf", "font/otf", include_bytes!("../public/display.otf")),
    ("/favicon.svg", "image/svg+xml", include_bytes!("../public/favicon.svg")),
    ("/FONT-LICENSE.txt", "text/plain", include_bytes!("../public/FONT-LICENSE.txt")),
];
/// encodeURIComponent: everything but A-Z a-z 0-9 - _ . ! ~ * ' ( ) is escaped.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub struct App {
    pub db: Db,
    pub origin: String,
    pub http: Box<dyn Http>,
    active: Mutex<HashSet<String>>,
    pub(crate) refreshes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl App {
    pub fn new(db: Db, origin: &str, http: Box<dyn Http>) -> Arc<App> {
        let origin = url::Url::parse(origin).expect("APP_ORIGIN").origin().ascii_serialization();
        Arc::new(App {
            db,
            origin,
            http,
            active: Mutex::default(),
            refreshes: Mutex::default(),
        })
    }

    fn services(self: &Arc<Self>, session: &str) -> Services {
        Services {
            app: self.clone(),
            session: session.into(),
        }
    }

    fn job(&self, id: &str) -> Result<Option<Job>, Problem> {
        let sql = format!("SELECT {} FROM jobs WHERE id=? AND status='running' AND retry_at<=?", Job::COLUMNS);
        self.db.get(&sql, (id, now()), Job::from_row)
    }

    /// Runs a transfer until it completes, waits or pauses; one runner per job.
    pub async fn run(self: Arc<Self>, id: String) {
        if !self.active.lock().unwrap().insert(id.clone()) {
            return;
        }
        let mut result = Ok(());
        while let Ok(Some(job)) = self.job(&id) {
            let svc = self.services(&job.session);
            result = advance(&self.db, &job, &svc).await;
            if result.is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
        if let Err(e) = result {
            let message = if e.known {
                e.message.as_str()
            } else {
                "An unexpected response interrupted the transfer. Resume to try again."
            };
            let (status, at) = if e.wait > 0 { ("waiting", now() + e.wait) } else { ("paused", 0) };
            let _ = self.db.run(
                "UPDATE jobs SET status=?,retry_at=?,message=? WHERE id=?",
                (status, at, message, &id),
            );
        }
        self.active.lock().unwrap().remove(&id);
    }

    /// Resumes jobs whose wait is over and starts a runner for every running job.
    pub fn wake(self: &Arc<Self>) {
        let _ = self.db.run(
            "UPDATE jobs SET status='running',message='' WHERE status='waiting' AND retry_at<=?",
            [now()],
        );
        for id in self.db.json("SELECT id FROM jobs WHERE status='running'", []).unwrap_or_default() {
            tokio::spawn(self.clone().run(id["id"].as_str().unwrap_or_default().into()));
        }
    }

    fn jobs_for(&self, session: &str) -> Result<Vec<Value>, Problem> {
        let mut jobs = self.db.json(
            "SELECT id,source,name,stage,status,loaded,total,cursor,added,skipped,retry_at,message,created FROM jobs WHERE session=? ORDER BY created DESC",
            [session],
        )?;
        for j in &mut jobs {
            j["parts"] = self
                .db
                .json(
                    "SELECT num,playlist FROM parts WHERE job=? AND playlist IS NOT NULL ORDER BY num",
                    [j["id"].as_str()],
                )?
                .into();
        }
        Ok(jobs)
    }
}

pub fn router(app: Arc<App>) -> axum::Router {
    axum::Router::new().fallback(handle).with_state(app)
}

fn json_response(status: u16, data: &Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(header::CONTENT_TYPE, "application/json")], data.to_string()).into_response()
}

fn redirect(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response()
}

fn notice(text: &str) -> Response {
    redirect(&format!("/?notice={}", utf8_percent_encode(text, COMPONENT)))
}

/// The JSON body of a POST: at most 4096 UTF-16 units, as in the Node version.
async fn payload(body: Body) -> Result<Value, Problem> {
    let too_large = || Problem::new("Request is too large.", 413);
    let bytes = to_bytes(body, 3 * 4096 + 1).await.map_err(|_| too_large())?;
    let data = String::from_utf8_lossy(&bytes);
    if data.encode_utf16().count() > 4096 {
        return Err(too_large());
    }
    match serde_json::from_str(if data.is_empty() { "{}" } else { &data }) {
        Ok(Value::Null) => Err(Problem::unexpected()),
        Ok(v) => Ok(v),
        Err(_) => Err(Problem::new("Invalid request.", 400)),
    }
}

fn session_cookie(cookie: &str) -> Option<&str> {
    cookie.split("; ").find_map(|c| {
        let v = c.strip_prefix("bt_session=")?.split(';').next()?;
        (v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(v)
    })
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

async fn handle(State(app): State<Arc<App>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    let mut res = route(&app, peer, req).await.unwrap_or_else(|e| {
        let (status, message) = if e.known {
            (e.status, e.message)
        } else {
            (500, "The request could not be completed.".into())
        };
        json_response(status, &json!({ "error": message }))
    });
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'"),
    );
    res
}

async fn route(app: &Arc<App>, peer: SocketAddr, req: Request) -> Result<Response, Problem> {
    let (parts, body) = req.into_parts();
    let (method, path) = (parts.method.clone(), parts.uri.path().to_string());
    let query: HashMap<String, String> = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .collect();
    let header = |name: header::HeaderName| parts.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    if method == Method::GET
        && let Some((_, kind, bytes)) = FILES.iter().find(|f| f.0 == path)
    {
        return Ok(([(header::CONTENT_TYPE, *kind)], *bytes).into_response());
    }
    if !path.starts_with("/api/") && !path.starts_with("/auth/") {
        return Err(Problem::new("Page not found.", 404));
    }
    let origin = app.origin.as_str();
    if method == Method::POST && header(header::ORIGIN) != origin {
        return Err(Problem::new(format!("Open BeatTransfer at {origin} to continue."), 403));
    }
    let known = session_cookie(header(header::COOKIE)).map(String::from);
    let known = match known {
        Some(s) if app.db.get("SELECT id FROM sessions WHERE id=?", [&s], |_| Ok(()))?.is_some() => Some(s),
        _ => None,
    };
    let fresh = known.is_none();
    let session = known.unwrap_or_else(|| {
        let mut b = [0u8; 32];
        rand::rng().fill_bytes(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect()
    });
    if fresh {
        app.db.run("INSERT INTO sessions VALUES (?)", [&session])?;
    }
    let mut res = dispatch(app, &session, peer, &method, &path, &query, header(header::HOST), body).await?;
    if fresh {
        let secure = if origin.starts_with("https:") { "; Secure" } else { "" };
        let cookie = format!("bt_session={session}; HttpOnly; SameSite=Lax; Path=/; Max-Age=31536000{secure}");
        res.headers_mut()
            .insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    }
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    app: &Arc<App>,
    session: &str,
    peer: SocketAddr,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    host: &str,
    body: Body,
) -> Result<Response, Problem> {
    let svc = app.services(session);
    let origin_url = url::Url::parse(&app.origin).unwrap();
    let local_setup = origin_url.host_str() == Some("127.0.0.1") && peer.ip().to_canonical().to_string() == "127.0.0.1";
    let get = method == Method::GET;
    let post = method == Method::POST;

    if path == "/api/state" && get {
        let mut accounts = serde_json::Map::new();
        for p in PROVIDERS {
            let editable = local_setup
                && app
                    .db
                    .get("SELECT 1 FROM app_keys WHERE session=? AND provider=?", (session, p), |_| Ok(()))?
                    .is_some();
            let name = svc.account(p)?.and_then(|a| a.name).filter(|n| !n.is_empty());
            accounts.insert(
                p.into(),
                json!({ "name": name, "configured": svc.configured(p)?, "callback": svc.config(p)?.redirect_uri, "editable": editable }),
            );
        }
        return Ok(json_response(
            200,
            &json!({ "accounts": accounts, "jobs": app.jobs_for(session)?, "localSetup": local_setup }),
        ));
    }
    if let Some(p) = path.strip_prefix("/api/setup/").filter(|p| PROVIDERS.contains(p))
        && post
    {
        if !local_setup {
            return Err(Problem::new("Configure credentials on the server.", 403));
        }
        let data = payload(body).await?;
        let fields = [&data["client_id"], &data["client_secret"]]
            .map(|v| v.as_str().filter(|s| !js_trim(s).is_empty() && s.encode_utf16().count() <= 1024));
        let [Some(id), Some(secret)] = fields else {
            return Err(Problem::new("Enter the client ID and client secret.", 400));
        };
        app.db.run(
            "INSERT OR REPLACE INTO app_keys VALUES (?,?,?,?)",
            (session, p, js_trim(id), js_trim(secret)),
        )?;
        return Ok(json_response(200, &json!({ "ready": true })));
    }
    if let Some(rest) = path.strip_prefix("/auth/").filter(|_| get) {
        let (p, callback) = rest.strip_suffix("/callback").map_or((rest, false), |p| (p, true));
        if PROVIDERS.contains(&p) {
            if !callback {
                if host != origin_url.host_str().unwrap_or("").to_string() + &origin_url.port().map(|p| format!(":{p}")).unwrap_or_default()
                {
                    return Ok(redirect(&format!("{}{path}", app.origin)));
                }
                let mut b = [0u8; 32];
                rand::rng().fill_bytes(&mut b);
                let state: String = b.iter().map(|x| format!("{x:02x}")).collect();
                app.db.run("DELETE FROM pending_auth WHERE expires<?", [now()])?;
                app.db
                    .run("INSERT INTO pending_auth VALUES (?,?,?,?)", (&state, session, p, now() + 600_000))?;
                return Ok(redirect(&svc.authorize(p, &state)?));
            }
            let state = query.get("state");
            let valid = app.db.run(
                "DELETE FROM pending_auth WHERE session=? AND provider=? AND state=? AND expires>?",
                (session, p, state, now()),
            )?;
            if valid == 0 {
                return Ok(notice("This sign-in link expired. Connect again."));
            }
            let Some(code) = query.get("code").filter(|c| !c.is_empty()) else {
                return Ok(notice("Sign-in was cancelled. You can reconnect anytime."));
            };
            return Ok(match svc.connect(p, code).await {
                Ok(()) => redirect("/"),
                Err(e) if e.known => notice(&e.message),
                Err(_) => notice("Sign-in failed. Please reconnect."),
            });
        }
    }
    if path == "/api/playlists" && get {
        let offset = query.get("offset").map(String::as_str).unwrap_or("0");
        let offset: i64 = if offset.is_empty() {
            0
        } else {
            offset.trim().parse().map_err(|_| Problem::new("Invalid page.", 400))?
        };
        if !(0..=9_007_199_254_740_991).contains(&offset) {
            return Err(Problem::new("Invalid page.", 400));
        }
        let page = svc
            .api("spotify", "me/playlists", json!({ "limit": 50, "offset": offset }), None)
            .await?;
        let account = svc.account("spotify")?.ok_or_else(Problem::unexpected)?;
        let me = account.profile_id.filter(|s| !s.is_empty()).unwrap_or(account.identity);
        let raw = page["items"].as_array().ok_or_else(Problem::unexpected)?;
        let items: Vec<Value> = raw
            .iter()
            .filter(|p| p.is_object() && (p["owner"]["id"] == me.as_str() || p["collaborative"] == true))
            .map(|p| {
                let total = [&p["items"]["total"], &p["tracks"]["total"]]
                    .into_iter()
                    .find(|t| !t.is_null())
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({ "id": p["id"], "name": p["name"], "total": total })
            })
            .collect();
        let next = page["next"].as_str().is_some_and(|s| !s.is_empty()) && !raw.is_empty();
        return Ok(json_response(
            200,
            &json!({ "items": items, "next": next.then(|| offset + raw.len() as i64) }),
        ));
    }
    if path == "/api/jobs" && post {
        let data = payload(body).await?;
        let source = data["source"]
            .as_str()
            .filter(|s| s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
        let Some(source) = source else {
            return Err(Problem::new("Choose a Spotify playlist.", 400));
        };
        let accounts = PROVIDERS.map(|p| svc.account(p).map(|a| a.map(|a| a.identity).filter(|i| !i.is_empty())));
        let [Some(spotify_user), Some(youtube_user)] = [accounts[0].clone()?, accounts[1].clone()?] else {
            return Err(Problem::new("Connect both accounts first.", 401));
        };
        let existing = || {
            app.db.get(
                "SELECT id FROM jobs WHERE session=? AND source=? AND status!='complete'",
                (session, source),
                |r| r.get::<_, String>(0),
            )
        };
        if let Some(id) = existing()? {
            return Ok(json_response(200, &json!({ "id": id })));
        }
        let fields = "id,name,snapshot_id,items(total),owner(id),collaborative";
        let info = svc
            .api("spotify", &format!("playlists/{source}"), json!({ "fields": fields }), None)
            .await?;
        if let Some(id) = existing()? {
            return Ok(json_response(200, &json!({ "id": id })));
        }
        let id = uuid::Uuid::new_v4().to_string();
        app.db.run(
            "INSERT INTO jobs (id,session,source,spotify_user,youtube_user,name,snapshot,total,status,created) VALUES (?,?,?,?,?,?,?,?,'running',?)",
            (&id, session, source, spotify_user, youtube_user, info["name"].as_str(), info["snapshot_id"].as_str(), info["items"]["total"].as_i64().unwrap_or(0), now()),
        )?;
        tokio::spawn(app.clone().run(id.clone()));
        return Ok(json_response(201, &json!({ "id": id })));
    }
    if let Some((id, action)) = path.strip_prefix("/api/jobs/").and_then(|r| r.split_once('/'))
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && ["resume", "skipped"].contains(&action)
    {
        let job = app
            .db
            .get("SELECT id,status,cursor FROM jobs WHERE id=? AND session=?", (id, session), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })?;
        let Some((id, status, cursor)) = job else {
            return Err(Problem::new("Transfer not found.", 404));
        };
        if action == "resume" && post {
            if status == "paused" {
                app.db
                    .run("UPDATE jobs SET status='running',retry_at=0,message='' WHERE id=?", [&id])?;
                tokio::spawn(app.clone().run(id.clone()));
            }
            return Ok(json_response(200, &json!({ "id": id })));
        }
        if action == "skipped" && get {
            let mut rows = app.db.json(
                "SELECT pos,title,artists,reason FROM tracks WHERE job=? AND reason IS NOT NULL AND pos<? ORDER BY pos",
                (&id, cursor),
            )?;
            for r in &mut rows {
                r["artists"] = serde_json::from_str(r["artists"].as_str().unwrap_or("[]")).unwrap_or_default();
            }
            return Ok(json_response(200, &Value::from(rows)));
        }
    }
    Err(Problem::new("Page not found.", 404))
}
