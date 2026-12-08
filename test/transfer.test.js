import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { openStore } from '../lib/store.js';
import { advance } from '../lib/transfer.js';
import { matchVideo, Problem } from '../lib/providers.js';

function fixture(count, capacity = Infinity) {
  const parts = [];
  const offsets = [];
  const service = {
    account: () => ({ identity: 'user' }),
    async api(provider, path, q, body) {
      if (provider === 'spotify') {
        if (!path.endsWith('/items')) return { snapshot_id: 'snapshot' };
        offsets.push(q.offset);
        const end = Math.min(count, q.offset + q.limit);
        const items = Array.from({ length: end - q.offset }, (_, i) => {
          const pos = q.offset + i;
          // Intentional duplicates at neighboring positions.
          return {
            item: {
              type: 'track',
              name: 'Track ' + Math.floor(pos / 2),
              artists: [{ name: 'Artist' }],
            },
          };
        });
        return { items, next: end < count, total: count };
      }
      if (path === 'search') {
        const title = q.q.replace(/ Artist$/, '');
        return {
          items: [{ id: { videoId: title }, snippet: { title, channelTitle: 'Artist - Topic' } }],
        };
      }
      if (path === 'playlists' && body) {
        const part = { id: 'part' + (parts.length + 1), snippet: body.snippet, tracks: [] };
        parts.push(part);
        return { id: part.id };
      }
      if (path === 'playlists' && q.mine) return { items: parts };
      if (path === 'playlists')
        return {
          items: [
            { contentDetails: { itemCount: parts.find((p) => p.id === q.id).tracks.length } },
          ],
        };
      if (path === 'playlistItems' && body) {
        const part = parts.find((p) => p.id === body.snippet.playlistId);
        if (part.tracks.length >= capacity)
          throw new Problem('full', 403, 'playlistContainsMaximumNumberOfVideos');
        part.tracks.push(body.snippet.resourceId.videoId);
        return { id: 'added' };
      }
      if (path === 'playlistItems') {
        const part = parts.find((p) => p.id === q.playlistId);
        return {
          items: part.tracks.flatMap((v, position) =>
            v === q.videoId ? [{ snippet: { position } }] : [],
          ),
        };
      }
      assert.fail('Unexpected call ' + path);
    },
  };
  return { parts, offsets, service };
}
function seed(db) {
  db.run(
    "INSERT INTO jobs (id,session,source,name,snapshot,spotify_user,youtube_user,status) VALUES ('job','session','source','Mix','snapshot','user','user','running')",
  );
}
const getJob = (db) => db.get("SELECT * FROM jobs WHERE id='job'");
async function finish(db, service) {
  let j = getJob(db);
  while (j.status !== 'complete') {
    await advance(db, j, service);
    j = getJob(db);
  }
  return j;
}

test('10,001 entries retain order and duplicates across pages and destination parts', async () => {
  const db = openStore(':memory:');
  seed(db);
  const { parts, offsets, service } = fixture(10001, 5000);
  const job = await finish(db, service);
  assert.equal(job.added, 10001);
  assert.equal(job.skipped, 0);
  assert.equal(offsets.length, 201);
  assert.deepEqual(
    parts.map((p) => p.snippet.title),
    ['Mix', 'Mix (Part 2)', 'Mix (Part 3)'],
  );
  assert.deepEqual(
    parts.flatMap((p) => p.tracks),
    Array.from({ length: 10001 }, (_, i) => 'Track ' + Math.floor(i / 2)),
  );
  db.close();
});

test('a restart recovers lost write responses, including a repeated video', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'bt-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, 'state.db');
  let db = openStore(path);
  seed(db);
  const { parts, service } = fixture(4);
  const api = service.api;
  let lostCreation = false,
    lostInsert = false;
  service.api = async (...args) => {
    const result = await api(...args);
    if (args[1] === 'playlists' && args[3] && !lostCreation) {
      lostCreation = true;
      throw new Problem('lost response', 503, 'network', 60000);
    }
    if (args[1] === 'playlistItems' && args[3] && parts[0].tracks.length === 2 && !lostInsert) {
      lostInsert = true;
      throw new Problem('lost response', 503, 'network', 60000);
    }
    return result;
  };
  for (let i = 0; i < 2; i++) {
    await assert.rejects(finish(db, service), { message: 'lost response' });
    db.close();
    db = openStore(path);
  }
  const job = await finish(db, service);
  assert.equal(parts.length, 1);
  assert.equal(job.added, 4);
  assert.deepEqual(parts[0].tracks, ['Track 0', 'Track 0', 'Track 1', 'Track 1']);
  db.close();
});

test('a daily quota interruption preserves the current match and position', async () => {
  const db = openStore(':memory:');
  seed(db);
  const { service, parts } = fixture(3);
  const api = service.api;
  let quota = true,
    searches = 0;
  service.api = async (...args) => {
    if (args[1] === 'search') searches++;
    if (args[1] === 'playlistItems' && args[3] && quota) {
      quota = false;
      throw new Problem('quota', 429, 'quotaExceeded', 1000);
    }
    return api(...args);
  };
  await assert.rejects(finish(db, service), { reason: 'quotaExceeded' });
  assert.equal(getJob(db).cursor, 0);
  assert.ok(db.get('SELECT video FROM tracks WHERE pos=0').video);
  await finish(db, service);
  assert.equal(searches, 3);
  assert.equal(parts[0].tracks.length, 3);
  db.close();
});

test('empty playlists and unsupported entries complete with accurate counts', async () => {
  for (const count of [0, 4]) {
    const db = openStore(':memory:');
    seed(db);
    const { service, parts } = fixture(count);
    const api = service.api;
    service.api = async (...args) => {
      if (count && args[1].endsWith('/items'))
        return {
          items: [
            { item: null },
            { is_local: true, item: { name: 'Local' } },
            { item: { name: 'Talk', type: 'episode' } },
            { item: { name: 'Unknown', type: 'track', artists: [] } },
          ],
          next: null,
          total: 4,
        };
      return api(...args);
    };
    const j = await finish(db, service);
    assert.equal(j.skipped, count);
    assert.equal(j.added, 0);
    assert.equal(parts.length, 1);
    db.close();
  }
});

test('matching requires artist and title and favors original music recordings', () => {
  const track = { title: 'Écho', artists: '["Example"]' };
  const hit = (videoId, title, channelTitle) => ({
    id: { videoId },
    snippet: { title, channelTitle },
  });
  assert.equal(
    matchVideo(track, [
      hit('wrong', 'Echo', 'Unrelated'),
      hit('cover', 'Echo cover', 'Example'),
      hit('ok', 'Echo', 'Example - Topic'),
    ]),
    'ok',
  );
  assert.equal(matchVideo(track, [hit('wrong', 'Something else', 'Example')]), null);
});
