#!/usr/bin/env bash
# Same SQLite file, Node then Rust: /api/state must be byte-identical. Usage: bench/parity.sh <node-checkout> <rust-binary>
d=$(mktemp -d); export APP_ORIGIN=http://127.0.0.1:3120 PORT=3120 DATA_FILE=$d/bt.sqlite
c="bt_session=$(printf 'a%.0s' {1..64})"
up() { "$@" >/dev/null 2>&1 & p=$!; until curl -sf -o /dev/null $APP_ORIGIN/; do sleep 0.05; done; }
up node "$1"/server.js; sqlite3 $DATA_FILE < "$(dirname "$0")"/seed.sql; curl -s -b $c $APP_ORIGIN/api/state > $d/node.json; kill $p; wait $p 2>/dev/null
up "$2"; curl -s -b $c $APP_ORIGIN/api/state > $d/rust.json; kill $p; wait $p 2>/dev/null
cmp $d/node.json $d/rust.json && echo "identical: $(wc -c < $d/rust.json) bytes"; rm -rf $d
