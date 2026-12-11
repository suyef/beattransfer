// The Node half of the engine benchmark: the 10,001-entry simulated transfer from
// test/transfer.test.js, run against the original lib/. Usage: node bench/engine.mjs <node-checkout> [runs]
import { pathToFileURL } from 'node:url';
const root = pathToFileURL(process.argv[2] + '/').href;
const { openStore } = await import(root + 'lib/store.js');
const { advance } = await import(root + 'lib/transfer.js');
const runs = Number(process.argv[3] || 5);

function service(count, capacity) {
  const parts = [];
  return {
    account: () => ({ identity: 'user' }),
    async api(provider, path, q, body) {
      if (provider === 'spotify') {
        if (!path.endsWith('/items')) return { snapshot_id: 'snapshot' };
        const end = Math.min(count, q.offset + q.limit);
        const items = Array.from({ length: end - q.offset }, (_, i) => ({
          item: { type: 'track', name: 'Track ' + Math.floor((q.offset + i) / 2), artists: [{ name: 'Artist' }] },
        }));
        return { items, next: end < count, total: count };
      }
      if (path === 'search') {
        const title = q.q.replace(/ Artist$/, '');
        return { items: [{ id: { videoId: title }, snippet: { title, channelTitle: 'Artist - Topic' } }] };
      }
      if (path === 'playlists' && body) {
        parts.push({ id: 'part' + (parts.length + 1), tracks: [] });
        return { id: parts.at(-1).id };
      }
      if (path === 'playlistItems' && body) {
        const part = parts.find((p) => p.id === body.snippet.playlistId);
        if (part.tracks.length >= capacity) {
          throw Object.assign(new Error('full'), { status: 403, reason: 'playlistContainsMaximumNumberOfVideos' });
        }
        part.tracks.push(body.snippet.resourceId.videoId);
        return { id: 'added' };
      }
      throw new Error('Unexpected call ' + path);
    },
  };
}

const times = [];
for (let r = 0; r < runs; r++) {
  const db = openStore(':memory:');
  db.run("INSERT INTO jobs (id,session,source,name,snapshot,spotify_user,youtube_user,status) VALUES ('job','session','source','Mix','snapshot','user','user','running')");
  const svc = service(10001, 5000);
  const start = performance.now();
  let steps = 0;
  for (let j = db.get("SELECT * FROM jobs WHERE id='job'"); j.status !== 'complete'; j = db.get("SELECT * FROM jobs WHERE id='job'")) {
    await advance(db, j, svc);
    steps++;
  }
  times.push(performance.now() - start);
  if (db.get("SELECT added FROM jobs WHERE id='job'").added !== 10001) throw new Error('wrong result');
  db.close();
  if (r === 0) console.error('steps', steps);
}
times.sort((a, b) => a - b);
console.log(JSON.stringify({ runtime: 'node ' + process.version, runs, median_ms: times[runs >> 1], min_ms: times[0] }));
