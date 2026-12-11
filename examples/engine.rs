//! The Rust half of the engine benchmark (bench/engine.mjs is the Node half): the
//! 10,001-entry simulated transfer from the tests. `cargo run --release --example engine [runs]`
use beattransfer::providers::Problem;
use beattransfer::store::Db;
use beattransfer::transfer::{Job, Service, advance};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Instant;

struct Sim {
    count: i64,
    capacity: usize,
    parts: Mutex<Vec<(String, Vec<String>)>>,
}

impl Service for Sim {
    fn identity(&self, _: &str) -> Result<Option<String>, Problem> {
        Ok(Some("user".into()))
    }
    async fn api(&self, provider: &str, path: &str, q: Value, body: Option<Value>) -> Result<Value, Problem> {
        let mut parts = self.parts.lock().unwrap();
        if provider == "spotify" {
            if !path.ends_with("/items") {
                return Ok(json!({"snapshot_id": "snapshot"}));
            }
            let offset = q["offset"].as_i64().unwrap();
            let end = self.count.min(offset + q["limit"].as_i64().unwrap());
            let items: Vec<Value> = (offset..end)
                .map(|p| json!({"item": {"type": "track", "name": format!("Track {}", p / 2), "artists": [{"name": "Artist"}]}}))
                .collect();
            return Ok(json!({"items": items, "next": end < self.count, "total": self.count}));
        }
        match (path, body) {
            ("search", _) => {
                let title = q["q"].as_str().unwrap().trim_end_matches(" Artist");
                Ok(json!({"items": [{"id": {"videoId": title}, "snippet": {"title": title, "channelTitle": "Artist - Topic"}}]}))
            }
            ("playlists", Some(_)) => {
                let id = format!("part{}", parts.len() + 1);
                parts.push((id.clone(), vec![]));
                Ok(json!({"id": id}))
            }
            ("playlistItems", Some(b)) => {
                let part = parts.iter_mut().find(|p| p.0 == b["snippet"]["playlistId"]).unwrap();
                if part.1.len() >= self.capacity {
                    return Err(Problem::retry("full", 403, "playlistContainsMaximumNumberOfVideos", 0));
                }
                part.1.push(b["snippet"]["resourceId"]["videoId"].as_str().unwrap().into());
                Ok(json!({"id": "added"}))
            }
            _ => panic!("Unexpected call {path}"),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runs: usize = std::env::args().nth(1).and_then(|r| r.parse().ok()).unwrap_or(5);
    let job = |db: &Db| {
        db.get(&format!("SELECT {} FROM jobs WHERE id='job'", Job::COLUMNS), [], Job::from_row)
            .unwrap()
            .unwrap()
    };
    let mut times = vec![];
    for _ in 0..runs {
        let db = Db::open(":memory:").unwrap();
        db.run("INSERT INTO jobs (id,session,source,name,snapshot,spotify_user,youtube_user,status) VALUES ('job','session','source','Mix','snapshot','user','user','running')", []).unwrap();
        let sim = Sim {
            count: 10_001,
            capacity: 5000,
            parts: Mutex::default(),
        };
        let start = Instant::now();
        let mut j = job(&db);
        while j.status != "complete" {
            advance(&db, &j, &sim).await.unwrap();
            j = job(&db);
        }
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(j.added, 10_001);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{}",
        json!({"runtime": "rust", "runs": runs, "median_ms": times[runs / 2], "min_ms": times[0]})
    );
}
