# BeatTransfer

Transfer a Spotify playlist to a private playlist in YouTube Music. The site uses Spotify’s Web API and the YouTube Data API v3. It matches tracks by title and artist, preserves source order and duplicates, and lists skipped entries.

## Run locally

BeatTransfer is a single Rust binary with SQLite and the web page built in. Install [Rust](https://rustup.rs), then:

```sh
cargo run --release
```

`PORT`, `HOST`, `APP_ORIGIN` and `DATA_FILE` work as before, and an existing `.data/beattransfer.sqlite` from the Node version opens unchanged.

Open **http://127.0.0.1:3000**. Choose **Connect Spotify** and **Connect YouTube Music** to configure the apps and sign in. The loopback setup forms save your OAuth app credentials on this computer for this browser session.

1. Create a Web API app in the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard). Register `http://127.0.0.1:3000/auth/spotify/callback`. For development mode the app owner needs Premium, and additional users need to be added to the app’s user list. [Spotify quota modes](https://developer.spotify.com/documentation/web-api/concepts/quota-modes)
2. In [Google Cloud Console](https://console.cloud.google.com/apis/credentials), enable **YouTube Data API v3**, configure the OAuth consent screen, and add your Google account as a test user if the app is in testing. Create a **Web application** OAuth client and register `http://127.0.0.1:3000/auth/youtube/callback`. Sign in with the YouTube channel where the playlist should appear.
3. Enter each app’s client ID and client secret in its setup form. After account consent, select a Spotify playlist and choose **Start transfer**. The History page shows progress, links to completed playlists and reasons for skips.

You can also copy `.env.example` to `.env` and set both providers’ credentials before starting the server. Set `APP_ORIGIN` to the exact origin you open in your browser. When using a different origin, register its callback URLs with both services. Spotify accepts HTTP on explicit loopback addresses and requires HTTPS elsewhere. [Redirect URI requirements](https://developer.spotify.com/documentation/web-api/concepts/redirect_uri)

## Large playlists

BeatTransfer reads the source in pages, checks that its Spotify snapshot stayed consistent, and saves the destination’s progress after each track. If YouTube reports that a playlist is full, BeatTransfer continues in a numbered part. The app imposes no track-count cap. Spotify limits playlist contents to those you own or collaborate on. [Spotify playlist access](https://developer.spotify.com/documentation/web-api/reference/get-playlists-items)

Daily YouTube quotas can make a large transfer take multiple days. The worker waits for the quota reset, honors rate-limit delays and retries temporary outages. Keep one server instance running against the database. Closing the browser is fine. Restarting the server resumes saved jobs. Keep the destination playlists unedited while a transfer is active so the worker can reconcile interrupted writes. [YouTube quota details](https://developers.google.com/youtube/data/determine_quota_cost)

YouTube Music displays the entries it recognizes as music. Search is restricted to YouTube’s music category. Local files, podcasts, unavailable tracks and uncertain matches are recorded in the skipped report. [YouTube Music playlists](https://support.google.com/youtubemusic/answer/7205933)

## Local state

SQLite stores OAuth tokens, locally entered client secrets and progress in `.data/beattransfer.sqlite`. The server restricts permissions on new data files. Keep the data directory private. A persistent HTTP-only cookie associates this browser with its accounts and history. Use the same browser profile and origin to return to a transfer. For an expired authorization, reconnect the original account and resume from History.

## Verify

```sh
cargo test
```

The tests use simulated service responses. They cover OAuth state and session isolation, a 10,001-entry playlist, destination rollover, restart recovery, ambiguous writes, quotas, duplicates and unmatched tracks.

## Performance

Measured against the Node version (`master`, Node 24.19) on the same machine; reproduce with the scripts in `bench/`.

| What | Node | Rust |
|---|---|---|
| 10,001-track simulated transfer (`examples/engine.rs`, `bench/engine.mjs`) | 2,117 ms | 453 ms |
| `GET /api/state`, 20 transfers, 32 clients (`bench/http.sh`) | 921 req/s, p99 71 ms | 3,063 req/s, p99 12 ms (one thread) |
| Peak memory under that load | 206 MB | 8.8 MB |

A real transfer is paced by YouTube’s daily quota, so it does not finish sooner; the server does less work per step and per request.
