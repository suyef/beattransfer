use beattransfer::{App, router, store::Db};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let origin = env("APP_ORIGIN").unwrap_or_else(|| format!("http://127.0.0.1:{}", env("PORT").unwrap_or("3000".into())));
    let url = url::Url::parse(&origin).expect("APP_ORIGIN must be a URL");
    // SAFETY: single-threaded at this point; restricts new data files to the owner.
    unsafe { libc_umask(0o077) };
    let db = Db::open(&env("DATA_FILE").unwrap_or(".data/beattransfer.sqlite".into())).expect("open database");
    let app = App::new(db, &origin, Box::new(reqwest::Client::new()));
    let port = env("PORT").and_then(|p| p.parse().ok()).or(url.port()).unwrap_or(3000);
    let host = env("HOST").unwrap_or("127.0.0.1".into());
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await.expect("bind");
    let waker = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tick.tick().await;
            waker.wake();
        }
    });
    println!("BeatTransfer is ready at {}", app.origin);
    axum::serve(listener, router(app).into_make_service_with_connect_info::<SocketAddr>())
        .await
        .unwrap();
}

unsafe extern "C" {
    #[link_name = "umask"]
    fn libc_umask(mask: u32) -> u32;
}
