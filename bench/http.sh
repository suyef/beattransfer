#!/usr/bin/env bash
# Starts one server, seeds it, measures startup, /api/state under load, and memory.
# Usage: bench/http.sh <name> <port> <load-binary> -- <server command...>
set -euo pipefail
name=$1 port=$2 load=$3; shift 4
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
export APP_ORIGIN=http://127.0.0.1:$port PORT=$port DATA_FILE=$dir/bt.sqlite
t0=$(date +%s%N); "$@" >/dev/null 2>&1 & pid=$!
until curl -sf -o /dev/null "$APP_ORIGIN/"; do sleep 0.002; done
startup=$(( ($(date +%s%N) - t0) / 1000000 ))
idle=$(awk '/VmRSS/{print $2}' /proc/$pid/status)
sqlite3 "$DATA_FILE" < "$(dirname "$0")/seed.sql"
cookie="bt_session=$(printf 'a%.0s' {1..64})"
"$load" "$APP_ORIGIN/api/state" "$cookie" 2000 32 >/dev/null   # warm-up
res=$("$load" "$APP_ORIGIN/api/state" "$cookie" 40000 32)
peak=$(awk '/VmHWM/{print $2}' /proc/$pid/status)
echo "{\"server\":\"$name\",\"startup_ms\":$startup,\"idle_rss_kb\":$idle,\"peak_rss_kb\":$peak,\"state\":$res}"
