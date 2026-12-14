use axum::body::{Body, to_bytes};
use axum::extract::connect_info::MockConnectInfo;
use axum::http::Request as HttpRequest;
use beattransfer::providers::{CLOCK_SHIFT, Fetched, Http, Request, Response, now};
use beattransfer::{App, router, store::Db};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ORIGIN: &str = "http://127.0.0.1:3000";
const SOURCE: &str = "1234567890abcdefghijAB";

/// Simulated Spotify, Google and YouTube endpoints.
#[derive(Default)]
struct Services {
    token_calls: Mutex<Vec<Request>>,
    inserted: Mutex<Vec<String>>,
    quota_used: AtomicBool,
}

fn reply(status: u16, body: Value) -> Option<Response> {
    Some(Response {
        status,
        retry_after: None,
        body: body.to_string().into_bytes(),
    })
}

struct Sim(Arc<Services>);

impl Http for Sim {
    fn send(&self, r: Request) -> Fetched<'_> {
        let this = &self.0;
        Box::pin(async move {
            let path = url::Url::parse(&r.url).unwrap().path().to_string();
            if path.ends_with("/token") {
                this.token_calls.lock().unwrap().push(r);
                return reply(
                    200,
                    json!({"access_token": "access", "refresh_token": "refresh", "expires_in": 3600}),
                );
            }
            assert!(r.headers.iter().any(|(k, v)| *k == "authorization" && v == "Bearer access"));
            let body: Value = r.body.as_deref().map(|b| serde_json::from_str(b).unwrap()).unwrap_or_default();
            match path.as_str() {
                "/v1/me" => reply(
                    200,
                    json!({"id": "owner", "account_id": "stable-user", "display_name": "Source account"}),
                ),
                p if p.ends_with("/channels") => reply(200, json!({"items": [{"id": "channel", "snippet": {"title": "Music account"}}]})),
                p if p.ends_with("/me/playlists") => reply(
                    200,
                    json!({"items": [{"id": SOURCE, "name": "My mix", "items": {"total": 1}, "owner": {"id": "owner"}}, {"id": "other", "owner": {"id": "another"}}], "next": null}),
                ),
                p if p.ends_with("/items") => reply(
                    200,
                    json!({"items": [{"item": {"type": "track", "name": "Song", "artists": [{"name": "Artist"}]}}], "total": 1, "next": null}),
                ),
                p if p.starts_with("/v1/playlists/") => reply(
                    200,
                    json!({"id": SOURCE, "name": "My mix", "snapshot_id": "snap", "items": {"total": 1}}),
                ),
                p if p.ends_with("/search") => {
                    if !this.quota_used.swap(true, SeqCst) {
                        return reply(403, json!({"error": {"errors": [{"reason": "quotaExceeded"}]}}));
                    }
                    reply(
                        200,
                        json!({"items": [{"id": {"videoId": "video"}, "snippet": {"title": "Song", "channelTitle": "Artist - Topic"}}]}),
                    )
                }
                p if p.ends_with("/playlists") => {
                    assert_eq!(body["status"]["privacyStatus"], "private");
                    reply(200, json!({"id": "dest"}))
                }
                p if p.ends_with("/playlistItems") => {
                    this.inserted
                        .lock()
                        .unwrap()
                        .push(body["snippet"]["resourceId"]["videoId"].as_str().unwrap().into());
                    reply(200, json!({"id": "entry"}))
                }
                other => panic!("Unexpected {other}"),
            }
        })
    }
}

/// A browser: keeps its session cookie between requests.
struct Browser {
    app: axum::Router,
    cookie: Mutex<String>,
}

struct Page {
    status: u16,
    location: String,
    body: Vec<u8>,
}

impl Page {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Browser {
    fn new(app: &Arc<App>) -> Browser {
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        Browser {
            app: router(app.clone()).layer(MockConnectInfo(peer)),
            cookie: Mutex::default(),
        }
    }

    async fn visit(&self, method: &str, url: &str, body: Option<Value>, origin: &str) -> Page {
        let req = HttpRequest::builder()
            .method(method)
            .uri(url)
            .header("origin", origin)
            .header("host", "127.0.0.1:3000")
            .header("cookie", self.cookie.lock().unwrap().clone())
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        if let Some(c) = res.headers().get("set-cookie") {
            *self.cookie.lock().unwrap() = c.to_str().unwrap().split(';').next().unwrap().into();
        }
        let location = res.headers().get("location").map_or("", |l| l.to_str().unwrap()).to_string();
        Page {
            status: res.status().as_u16(),
            location,
            body: to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec(),
        }
    }

    async fn get(&self, url: &str) -> Page {
        self.visit("GET", url, None, ORIGIN).await
    }

    async fn post(&self, url: &str, body: Value) -> Page {
        self.visit("POST", url, Some(body), ORIGIN).await
    }

    async fn job_until(&self, status: &str) -> Value {
        for _ in 0..500 {
            let job = self.get("/api/state").await.json()["jobs"][0].clone();
            if job["status"] == status {
                return job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        panic!("job never reached {status}");
    }
}

#[tokio::test]
async fn connection_setup_oauth_playlist_selection_transfer_and_private_history() {
    let sim = Arc::new(Services::default());
    let app = App::new(Db::open(":memory:").unwrap(), ORIGIN, Box::new(Sim(sim.clone())));
    let (visit, other) = (Browser::new(&app), Browser::new(&app));

    assert!(String::from_utf8_lossy(&visit.get("/").await.body).contains("Playlist transfer"));
    assert_eq!(visit.get("/.env").await.status, 404);
    assert_eq!(visit.get("/api/state").await.json()["accounts"]["spotify"]["name"], Value::Null);
    assert_eq!(visit.post("/api/jobs", json!({"source": SOURCE})).await.status, 401);
    assert_eq!(
        visit
            .visit("POST", "/api/setup/spotify", None, "https://unrelated.example")
            .await
            .status,
        403
    );
    for p in ["spotify", "youtube"] {
        assert_eq!(
            visit
                .post(&format!("/api/setup/{p}"), json!({"client_id": "id", "client_secret": "secret"}))
                .await
                .status,
            200
        );
        let auth = url::Url::parse(&visit.get(&format!("/auth/{p}")).await.location).unwrap();
        let param = |k: &str| auth.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned()).unwrap();
        assert_eq!(param("redirect_uri"), format!("{ORIGIN}/auth/{p}/callback"));
        let callback = format!("/auth/{p}/callback?code=test&state={}", param("state"));
        assert!(other.get(&callback).await.location.contains("expired"));
        assert_eq!(visit.get(&callback).await.location, "/");
        assert!(visit.get(&callback).await.location.contains("expired"));
    }
    {
        let calls = sim.token_calls.lock().unwrap();
        assert!(
            calls[0]
                .headers
                .iter()
                .any(|(k, v)| *k == "authorization" && v.starts_with("Basic "))
        );
        let body: Vec<(String, String)> = url::form_urlencoded::parse(calls[1].body.as_deref().unwrap().as_bytes())
            .into_owned()
            .collect();
        assert!(body.contains(&("client_secret".into(), "secret".into())));
    }
    assert_eq!(
        visit.get("/api/playlists").await.json()["items"],
        json!([{"id": SOURCE, "name": "My mix", "total": 1}])
    );
    assert_eq!(visit.post("/api/jobs", json!({"source": SOURCE})).await.status, 201);

    let job = visit.job_until("waiting").await;
    assert!(job["retry_at"].as_i64().unwrap() > now());
    assert_eq!(visit.post("/api/jobs", json!({"source": SOURCE})).await.json()["id"], job["id"]);
    CLOCK_SHIFT.store(job["retry_at"].as_i64().unwrap() + 1 - now(), SeqCst);
    app.wake();
    let job = visit.job_until("complete").await;
    assert_eq!(job["added"], 1);
    assert_eq!(job["parts"][0]["playlist"], "dest");
    assert_eq!(*sim.inserted.lock().unwrap(), ["video"]);
    assert_eq!(other.get("/api/state").await.json()["jobs"], json!([]));
    assert_eq!(
        other
            .get(&format!("/api/jobs/{}/skipped", job["id"].as_str().unwrap()))
            .await
            .status,
        404
    );
}
