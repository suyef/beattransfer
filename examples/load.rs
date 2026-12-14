//! A fixed-concurrency HTTP load generator used for both servers.
//! `load <url> <cookie> <requests> <concurrency>` prints requests/s and latency percentiles.
use std::time::Instant;

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (url, cookie) = (a[1].clone(), a[2].clone());
    let (total, conc): (usize, usize) = (a[3].parse().unwrap(), a[4].parse().unwrap());
    let client = reqwest::Client::new();
    let start = Instant::now();
    let tasks: Vec<_> = (0..conc)
        .map(|_| {
            let (client, url, cookie) = (client.clone(), url.clone(), cookie.clone());
            tokio::spawn(async move {
                let mut lat = vec![];
                for _ in 0..total / conc {
                    let t = Instant::now();
                    let r = client.get(&url).header("cookie", &cookie).send().await.unwrap();
                    assert!(r.status().is_success());
                    r.bytes().await.unwrap();
                    lat.push(t.elapsed().as_secs_f64() * 1e3);
                }
                lat
            })
        })
        .collect();
    let mut lat = vec![];
    for t in tasks {
        lat.extend(t.await.unwrap());
    }
    let secs = start.elapsed().as_secs_f64();
    lat.sort_by(f64::total_cmp);
    let p = |q: f64| lat[((lat.len() as f64 * q) as usize).min(lat.len() - 1)];
    println!(
        "{{\"rps\":{:.0},\"p50_ms\":{:.3},\"p99_ms\":{:.3}}}",
        lat.len() as f64 / secs,
        p(0.5),
        p(0.99)
    );
}
