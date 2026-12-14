use beattransfer::providers::{Problem, match_video};
use beattransfer::store::Db;
use beattransfer::transfer::{Job, Service, advance};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

struct Part {
    id: String,
    snippet: Value,
    tracks: Vec<String>,
}

/// A simulated Spotify source of `count` entries (neighbours duplicated) and a
/// YouTube destination whose playlists hold at most `capacity` videos.
#[derive(Default)]
struct Fixture {
    count: i64,
    capacity: usize,
    parts: Mutex<Vec<Part>>,
    offsets: Mutex<Vec<i64>>,
    items: Option<Value>,
    lose_writes: bool,
    lost_creation: AtomicBool,
    lost_insert: AtomicBool,
    quota_once: AtomicBool,
    searches: AtomicUsize,
}

fn fixture(count: i64) -> Fixture {
    Fixture {
        count,
        capacity: usize::MAX,
        ..Fixture::default()
    }
}

impl Fixture {
    fn simulate(&self, provider: &str, path: &str, q: &Value, body: &Option<Value>) -> Result<Value, Problem> {
        let mut parts = self.parts.lock().unwrap();
        if provider == "spotify" {
            if !path.ends_with("/items") {
                return Ok(json!({"snapshot_id": "snapshot"}));
            }
            if let Some(items) = &self.items {
                return Ok(json!({"items": items, "next": null, "total": 4}));
            }
            let offset = q["offset"].as_i64().unwrap();
            self.offsets.lock().unwrap().push(offset);
            let end = self.count.min(offset + q["limit"].as_i64().unwrap());
            let items: Vec<Value> = (offset..end)
                .map(|pos| json!({"item": {"type": "track", "name": format!("Track {}", pos / 2), "artists": [{"name": "Artist"}]}}))
                .collect();
            return Ok(json!({"items": items, "next": end < self.count, "total": self.count}));
        }
        let find = |parts: &[Part], id: &Value| parts.iter().position(|p| p.id == id.as_str().unwrap()).unwrap();
        match (path, body) {
            ("search", _) => {
                self.searches.fetch_add(1, SeqCst);
                let title = q["q"].as_str().unwrap().trim_end_matches(" Artist");
                Ok(json!({"items": [{"id": {"videoId": title}, "snippet": {"title": title, "channelTitle": "Artist - Topic"}}]}))
            }
            ("playlists", Some(b)) => {
                let id = format!("part{}", parts.len() + 1);
                parts.push(Part {
                    id: id.clone(),
                    snippet: b["snippet"].clone(),
                    tracks: vec![],
                });
                Ok(json!({"id": id}))
            }
            ("playlists", None) if q["mine"] == true => {
                Ok(json!({"items": parts.iter().map(|p| json!({"id": p.id, "snippet": p.snippet})).collect::<Vec<_>>()}))
            }
            ("playlists", None) => Ok(json!({"items": [{"contentDetails": {"itemCount": parts[find(&parts, &q["id"])].tracks.len()}}]})),
            ("playlistItems", Some(b)) => {
                let i = find(&parts, &b["snippet"]["playlistId"]);
                if parts[i].tracks.len() >= self.capacity {
                    return Err(Problem::retry("full", 403, "playlistContainsMaximumNumberOfVideos", 0));
                }
                parts[i].tracks.push(b["snippet"]["resourceId"]["videoId"].as_str().unwrap().into());
                Ok(json!({"id": "added"}))
            }
            ("playlistItems", None) => {
                let p = &parts[find(&parts, &q["playlistId"])];
                let hits: Vec<Value> = p
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| **v == q["videoId"])
                    .map(|(i, _)| json!({"snippet": {"position": i}}))
                    .collect();
                Ok(json!({"items": hits}))
            }
            _ => panic!("Unexpected call {path}"),
        }
    }
}

impl Service for Fixture {
    fn identity(&self, _: &str) -> Result<Option<String>, Problem> {
        Ok(Some("user".into()))
    }
    async fn api(&self, provider: &str, path: &str, query: Value, body: Option<Value>) -> Result<Value, Problem> {
        if path == "playlistItems" && body.is_some() && self.quota_once.swap(false, SeqCst) {
            return Err(Problem::retry("quota", 429, "quotaExceeded", 1000));
        }
        let result = self.simulate(provider, path, &query, &body)?;
        let lost = Problem::retry("lost response", 503, "network", 60_000);
        if self.lose_writes && body.is_some() {
            if path == "playlists" && !self.lost_creation.swap(true, SeqCst) {
                return Err(lost);
            }
            if path == "playlistItems" && self.parts.lock().unwrap()[0].tracks.len() == 2 && !self.lost_insert.swap(true, SeqCst) {
                return Err(lost);
            }
        }
        Ok(result)
    }
}

fn seed(db: &Db) {
    db.run(
        "INSERT INTO jobs (id,session,source,name,snapshot,spotify_user,youtube_user,status) VALUES ('job','session','source','Mix','snapshot','user','user','running')",
        [],
    )
    .unwrap();
}

fn job(db: &Db) -> Job {
    db.get(&format!("SELECT {} FROM jobs WHERE id='job'", Job::COLUMNS), [], Job::from_row)
        .unwrap()
        .unwrap()
}

async fn finish(db: &Db, service: &Fixture) -> Result<Job, Problem> {
    let mut j = job(db);
    while j.status != "complete" {
        advance(db, &j, service).await?;
        j = job(db);
    }
    Ok(j)
}

#[tokio::test]
async fn ten_thousand_and_one_entries_keep_order_and_duplicates_across_pages_and_parts() {
    let db = Db::open(":memory:").unwrap();
    seed(&db);
    let service = Fixture {
        capacity: 5000,
        ..fixture(10_001)
    };
    let j = finish(&db, &service).await.unwrap();
    assert_eq!((j.added, j.skipped), (10_001, 0));
    assert_eq!(service.offsets.lock().unwrap().len(), 201);
    let parts = service.parts.lock().unwrap();
    let titles: Vec<&str> = parts.iter().map(|p| p.snippet["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Mix", "Mix (Part 2)", "Mix (Part 3)"]);
    let tracks: Vec<String> = parts.iter().flat_map(|p| p.tracks.clone()).collect();
    assert_eq!(tracks, (0..10_001).map(|i| format!("Track {}", i / 2)).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_restart_recovers_lost_write_responses_including_a_repeated_video() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let path = path.to_str().unwrap();
    let mut db = Db::open(path).unwrap();
    seed(&db);
    let service = Fixture {
        lose_writes: true,
        ..fixture(4)
    };
    for _ in 0..2 {
        assert_eq!(finish(&db, &service).await.unwrap_err().message, "lost response");
        drop(db);
        db = Db::open(path).unwrap();
    }
    let j = finish(&db, &service).await.unwrap();
    let parts = service.parts.lock().unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(j.added, 4);
    assert_eq!(parts[0].tracks, ["Track 0", "Track 0", "Track 1", "Track 1"]);
}

#[tokio::test]
async fn a_daily_quota_interruption_preserves_the_current_match_and_position() {
    let db = Db::open(":memory:").unwrap();
    seed(&db);
    let service = fixture(3);
    service.quota_once.store(true, SeqCst);
    assert_eq!(finish(&db, &service).await.unwrap_err().reason, "quotaExceeded");
    assert_eq!(job(&db).cursor, 0);
    let video: Option<String> = db.get("SELECT video FROM tracks WHERE pos=0", [], |r| r.get(0)).unwrap().unwrap();
    assert!(video.is_some());
    finish(&db, &service).await.unwrap();
    assert_eq!(service.searches.load(SeqCst), 3);
    assert_eq!(service.parts.lock().unwrap()[0].tracks.len(), 3);
}

#[tokio::test]
async fn empty_playlists_and_unsupported_entries_complete_with_accurate_counts() {
    for count in [0, 4] {
        let db = Db::open(":memory:").unwrap();
        seed(&db);
        let items = json!([
            {"item": null},
            {"is_local": true, "item": {"name": "Local"}},
            {"item": {"name": "Talk", "type": "episode"}},
            {"item": {"name": "Unknown", "type": "track", "artists": []}},
        ]);
        let service = Fixture {
            items: (count > 0).then_some(items),
            ..fixture(count)
        };
        let j = finish(&db, &service).await.unwrap();
        assert_eq!((j.skipped, j.added), (count, 0));
        assert_eq!(service.parts.lock().unwrap().len(), 1);
    }
}

#[test]
fn matching_requires_artist_and_title_and_favors_original_music_recordings() {
    let hit = |id: &str, title: &str, channel: &str| json!({"id": {"videoId": id}, "snippet": {"title": title, "channelTitle": channel}});
    let artists = [json!("Example")];
    let hits = [
        hit("wrong", "Echo", "Unrelated"),
        hit("cover", "Echo cover", "Example"),
        hit("ok", "Echo", "Example - Topic"),
    ];
    assert_eq!(match_video("Écho", &artists, &hits).as_deref(), Some("ok"));
    assert_eq!(match_video("Écho", &artists, &[hit("wrong", "Something else", "Example")]), None);
}
