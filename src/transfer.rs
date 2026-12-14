use crate::providers::{Problem, Services, match_video};
use crate::store::Db;
use serde_json::{Value, json};
use std::future::Future;

/// What the transfer engine needs from the providers; tests supply a simulation.
pub trait Service: Sync {
    fn identity(&self, provider: &str) -> Result<Option<String>, Problem>;
    fn api(&self, provider: &str, path: &str, query: Value, body: Option<Value>) -> impl Future<Output = Result<Value, Problem>> + Send;
}

impl Service for Services {
    fn identity(&self, p: &str) -> Result<Option<String>, Problem> {
        Ok(self.account(p)?.map(|a| a.identity))
    }
    fn api(&self, p: &str, path: &str, query: Value, body: Option<Value>) -> impl Future<Output = Result<Value, Problem>> + Send {
        Services::api(self, p, path, query, body)
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    pub spotify_user: Option<String>,
    pub youtube_user: Option<String>,
    pub name: String,
    pub snapshot: Option<String>,
    pub source: String,
    pub status: String,
    pub stage: String,
    pub loaded: i64,
    pub cursor: i64,
    pub added: i64,
    pub skipped: i64,
    pub retry_at: i64,
    pub session: String,
}

impl Job {
    pub const COLUMNS: &str = "id,spotify_user,youtube_user,name,snapshot,source,status,stage,loaded,cursor,added,skipped,retry_at,session";
    pub fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Job> {
        Ok(Job {
            id: r.get(0)?,
            spotify_user: r.get(1)?,
            youtube_user: r.get(2)?,
            name: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            snapshot: r.get(4)?,
            source: r.get(5)?,
            status: r.get(6)?,
            stage: r.get(7)?,
            loaded: r.get(8)?,
            cursor: r.get(9)?,
            added: r.get(10)?,
            skipped: r.get(11)?,
            retry_at: r.get(12)?,
            session: r.get(13)?,
        })
    }
}

struct Part {
    num: i64,
    playlist: Option<String>,
    amount: i64,
    creating: bool,
}

struct Track {
    title: String,
    artists: String,
    video: Option<String>,
    reason: Option<String>,
    writing: bool,
    spotify_id: Option<String>,
}

fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false)) && v != &json!(0) && v != &json!("")
}

/// Advances a transfer by one step: reads one source page, matches one track,
/// creates one destination playlist or inserts one entry. Every step commits its
/// progress, so a crash or lost response resumes where it stopped.
pub async fn advance(db: &Db, job: &Job, service: &impl Service) -> Result<(), Problem> {
    let id = job.id.as_str();
    let call = async |provider: &str, expected: &Option<String>, path: String, query: Value, body: Option<Value>| {
        if service.identity(provider)? != *expected {
            return Err(Problem::new(
                "Reconnect the accounts originally used for this transfer, then resume.",
                401,
            ));
        }
        service.api(provider, &path, query, body).await
    };
    let spotify = async |path: String, query: Value| call("spotify", &job.spotify_user, path, query, None).await;
    let youtube = async |path: &str, query: Value, body: Option<Value>| call("youtube", &job.youtube_user, path.into(), query, body).await;

    if job.stage == "read" {
        let page = spotify(
            format!("playlists/{}/items", job.source),
            json!({"limit": 50, "offset": job.loaded, "additional_types": "track,episode"}),
        )
        .await?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        let next = truthy(&page["next"]);
        if next && items.is_empty() {
            return Err(Problem::new("Spotify returned an empty page. Resume to try again.", 400));
        }
        if !next {
            let check = spotify(format!("playlists/{}", job.source), json!({"fields": "snapshot_id"})).await?;
            let snapshot = check["snapshot_id"].as_str().map(String::from);
            if snapshot != job.snapshot {
                return db
                    .atomic(|c| {
                        c.execute("DELETE FROM tracks WHERE job=?", [id])?;
                        c.execute("UPDATE jobs SET loaded=0,snapshot=? WHERE id=?", (snapshot, id))
                    })
                    .map(drop);
            }
        }
        return db
            .atomic(|c| {
                let mut insert = c.prepare_cached("INSERT INTO tracks (job,pos,title,artists,reason,spotify_id) VALUES (?,?,?,?,?,?)")?;
                for (i, entry) in items.iter().enumerate() {
                    let track = [&entry["item"], &entry["track"]].into_iter().find(|t| truthy(t));
                    let reason = match track {
                        None => Some("Unavailable on Spotify"),
                        Some(t) if truthy(&entry["is_local"]) || truthy(&t["is_local"]) => Some("Local file"),
                        Some(t) if t["type"] != "track" => Some("Not a music track"),
                        _ => None,
                    };
                    let t = track.unwrap_or(&Value::Null);
                    let artists: Vec<Value> = t["artists"].as_array().into_iter().flatten().map(|a| a["name"].clone()).collect();
                    let title = t["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Unavailable track");
                    let spotify_id = t["id"].as_str();
                    insert.execute((
                        id,
                        job.loaded + i as i64,
                        title,
                        Value::from(artists).to_string(),
                        reason,
                        spotify_id,
                    ))?;
                }
                let loaded = job.loaded + items.len() as i64;
                let total = if next { page["total"].as_i64().unwrap_or(0) } else { loaded };
                c.execute(
                    "UPDATE jobs SET loaded=?,total=?,stage=? WHERE id=?",
                    (loaded, total, if next { "read" } else { "write" }, id),
                )
            })
            .map(drop);
    }

    let part_sql = "SELECT num,playlist,amount,creating FROM parts WHERE job=? ORDER BY num DESC LIMIT 1";
    let part = db.get(part_sql, [id], |r| {
        Ok(Part {
            num: r.get(0)?,
            playlist: r.get(1)?,
            amount: r.get(2)?,
            creating: r.get::<_, i64>(3)? != 0,
        })
    })?;
    let mut part = match part {
        Some(p) => p,
        None => {
            db.run("INSERT INTO parts (job,num) VALUES (?,1)", [id])?;
            Part {
                num: 1,
                playlist: None,
                amount: 0,
                creating: false,
            }
        }
    };
    if job.cursor == job.loaded && part.playlist.is_some() {
        db.run("UPDATE jobs SET status='complete',message='' WHERE id=?", [id])?;
        return Ok(());
    }
    let track = db.get(
        "SELECT title,artists,video,reason,writing,spotify_id FROM tracks WHERE job=? AND pos=?",
        (id, job.cursor),
        |r| {
            Ok(Track {
                title: r.get(0)?,
                artists: r.get(1)?,
                video: r.get(2)?,
                reason: r.get(3)?,
                writing: r.get::<_, i64>(4)? != 0,
                spotify_id: r.get(5)?,
            })
        },
    )?;
    let skip = |reason: &str| {
        db.atomic(|c| {
            c.execute(
                "UPDATE tracks SET reason=?,writing=0 WHERE job=? AND pos=?",
                (reason, id, job.cursor),
            )?;
            c.execute("UPDATE jobs SET cursor=cursor+1,skipped=skipped+1 WHERE id=?", [id])
        })
        .map(drop)
    };
    if let Some(reason) = track.as_ref().and_then(|t| t.reason.clone()) {
        return skip(&reason);
    }
    let mut track = track;
    if let Some(t) = track.as_mut().filter(|t| t.video.is_none()) {
        if let Some(sid) = &t.spotify_id {
            t.video = db.get(
                "SELECT video FROM tracks WHERE job=? AND spotify_id=? AND video IS NOT NULL AND reason IS NULL LIMIT 1",
                (id, sid),
                |r| r.get(0),
            )?;
        }
        if t.video.is_none() {
            let artists: Vec<Value> = serde_json::from_str(&t.artists).unwrap_or_default();
            let names: Vec<String> = artists
                .iter()
                .map(|a| a.as_str().map_or_else(|| a.to_string(), String::from))
                .collect();
            let q = format!("{} {}", t.title, names.join(" "));
            let hits = youtube(
                "search",
                json!({"part": "snippet", "type": "video", "videoCategoryId": "10", "q": q, "maxResults": 8}),
                None,
            )
            .await?;
            t.video = match_video(&t.title, &artists, hits["items"].as_array().map_or(&[], Vec::as_slice));
        }
        let Some(video) = &t.video else {
            return skip("No confident music match");
        };
        db.run("UPDATE tracks SET video=? WHERE job=? AND pos=?", (video, id, job.cursor))?;
    }

    let Some(playlist) = part.playlist.clone() else {
        let marker = format!("BeatTransfer {id} / {}", part.num);
        // A failed response can follow a successful remote write. Recover its ID first.
        if part.creating {
            let mut token = String::new();
            loop {
                let page = youtube(
                    "playlists",
                    json!({"part": "snippet", "mine": true, "maxResults": 50, "pageToken": token}),
                    None,
                )
                .await?;
                part.playlist = page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["snippet"]["description"] == marker.as_str())
                    .and_then(|p| p["id"].as_str().map(String::from));
                token = page["nextPageToken"].as_str().unwrap_or_default().to_string();
                if token.is_empty() || part.playlist.is_some() {
                    break;
                }
            }
        }
        if part.playlist.is_none() {
            db.run("UPDATE parts SET creating=1 WHERE job=? AND num=?", (id, part.num))?;
            let suffix = if part.num == 1 {
                String::new()
            } else {
                format!(" (Part {})", part.num)
            };
            let name = job.name.replace(['<', '>'], "");
            let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("Spotify playlist");
            let title: String = name.chars().take(140 - suffix.chars().count()).chain(suffix.chars()).collect();
            let body = json!({"snippet": {"title": title, "description": marker}, "status": {"privacyStatus": "private"}});
            let created = youtube("playlists", json!({"part": "snippet,status"}), Some(body)).await?;
            part.playlist = created["id"].as_str().map(String::from);
        }
        db.run(
            "UPDATE parts SET playlist=?,creating=0 WHERE job=? AND num=?",
            (&part.playlist, id, part.num),
        )?;
        return Ok(());
    };
    let track = track.ok_or_else(Problem::unexpected)?;
    let video = track.video.clone().unwrap_or_default();
    let added = || {
        db.atomic(|c| {
            c.execute("UPDATE tracks SET writing=0 WHERE job=? AND pos=?", (id, job.cursor))?;
            c.execute("UPDATE parts SET amount=amount+1 WHERE job=? AND num=?", (id, part.num))?;
            c.execute("UPDATE jobs SET cursor=cursor+1,added=added+1 WHERE id=?", [id])
        })
        .map(drop)
    };
    if track.writing {
        let detail = youtube("playlists", json!({"part": "contentDetails", "id": playlist}), None).await?;
        let count = detail["items"][0]["contentDetails"]["itemCount"].as_i64();
        if count == Some(part.amount + 1) {
            let mut token = String::new();
            loop {
                let page = youtube(
                    "playlistItems",
                    json!({"part": "snippet", "playlistId": playlist, "videoId": video, "maxResults": 50, "pageToken": token}),
                    None,
                )
                .await?;
                if page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|i| i["snippet"]["position"] == part.amount)
                {
                    return added();
                }
                token = page["nextPageToken"].as_str().unwrap_or_default().to_string();
                if token.is_empty() {
                    break;
                }
            }
        }
        if count != Some(part.amount) {
            return Err(Problem::new(
                "The destination playlist changed. Restore its previous order and contents, then resume.",
                400,
            ));
        }
    }
    db.run("UPDATE tracks SET writing=1 WHERE job=? AND pos=?", (id, job.cursor))?;
    let body = json!({"snippet": {"playlistId": playlist, "resourceId": {"kind": "youtube#video", "videoId": video}}});
    match youtube("playlistItems", json!({"part": "snippet"}), Some(body)).await {
        Ok(_) => added(),
        Err(e) if e.reason == "playlistContainsMaximumNumberOfVideos" => db
            .atomic(|c| {
                c.execute("UPDATE tracks SET writing=0 WHERE job=? AND pos=?", (id, job.cursor))?;
                c.execute("INSERT INTO parts (job,num) VALUES (?,?)", (id, part.num + 1))
            })
            .map(drop),
        Err(e) if ["videoNotFound", "videoUnavailable"].contains(&e.reason.as_str()) => skip("Video unavailable on YouTube"),
        Err(e) => {
            if e.known && e.status > 0 && e.status < 500 {
                db.run("UPDATE tracks SET writing=0 WHERE job=? AND pos=?", (id, job.cursor))?;
            }
            Err(e)
        }
    }
}
