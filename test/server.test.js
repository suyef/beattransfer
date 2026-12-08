import test from 'node:test';
import assert from 'node:assert/strict';
import { Readable } from 'node:stream';

const origin = 'http://127.0.0.1:3000';
process.env.DATA_FILE = ':memory:';
process.env.APP_ORIGIN = origin;
const { server, wake } = await import('../server.js');

function browser() {
  let cookie = '';
  return (url, { method = 'GET', body, requestOrigin = origin } = {}) =>
    new Promise((resolve) => {
      const req = Readable.from(body ? [Buffer.from(JSON.stringify(body))] : []);
      Object.assign(req, {
        method,
        url,
        headers: { origin: requestOrigin, cookie, host: '127.0.0.1:3000' },
        socket: { remoteAddress: '127.0.0.1' },
      });
      const headers = {};
      let status = 200;
      const res = {
        setHeader(k, v) {
          headers[k] = v;
        },
        writeHead(s, h) {
          status = s;
          Object.assign(headers, h);
        },
        end(data) {
          if (headers['Set-Cookie']) cookie = headers['Set-Cookie'].split(';')[0];
          resolve({
            status,
            headers,
            data: headers['Content-Type'] === 'application/json' ? JSON.parse(data) : data,
          });
        },
      };
      server.emit('request', req, res);
    });
}

test('connection setup, OAuth, playlist selection, transfer and private history', async (t) => {
  const visit = browser(),
    other = browser();
  const source = '1234567890abcdefghijAB';
  const tokenCalls = [];
  const inserted = [];
  let quota = true;
  t.mock.method(globalThis, 'fetch', async (url, opts) => {
    const u = new URL(url);
    if (u.pathname.endsWith('/token')) {
      tokenCalls.push({ url: u.href, auth: opts.headers.Authorization, body: opts.body });
      return Response.json({ access_token: 'access', refresh_token: 'refresh', expires_in: 3600 });
    }
    assert.equal(opts.headers.Authorization, 'Bearer access');
    if (u.pathname === '/v1/me')
      return Response.json({
        id: 'owner',
        account_id: 'stable-user',
        display_name: 'Source account',
      });
    if (u.pathname.endsWith('/channels'))
      return Response.json({ items: [{ id: 'channel', snippet: { title: 'Music account' } }] });
    if (u.pathname.endsWith('/me/playlists'))
      return Response.json({
        items: [
          { id: source, name: 'My mix', items: { total: 1 }, owner: { id: 'owner' } },
          { id: 'other', owner: { id: 'another' } },
        ],
        next: null,
      });
    if (u.pathname.endsWith('/items'))
      return Response.json({
        items: [{ item: { type: 'track', name: 'Song', artists: [{ name: 'Artist' }] } }],
        total: 1,
        next: null,
      });
    if (u.pathname.startsWith('/v1/playlists/'))
      return Response.json({
        id: source,
        name: 'My mix',
        snapshot_id: 'snap',
        items: { total: 1 },
      });
    if (u.pathname.endsWith('/search')) {
      if (quota) {
        quota = false;
        return Response.json({ error: { errors: [{ reason: 'quotaExceeded' }] } }, { status: 403 });
      }
      return Response.json({
        items: [
          { id: { videoId: 'video' }, snippet: { title: 'Song', channelTitle: 'Artist - Topic' } },
        ],
      });
    }
    if (u.pathname.endsWith('/playlists')) {
      assert.equal(JSON.parse(opts.body).status.privacyStatus, 'private');
      return Response.json({ id: 'dest' });
    }
    if (u.pathname.endsWith('/playlistItems')) {
      inserted.push(JSON.parse(opts.body).snippet.resourceId.videoId);
      return Response.json({ id: 'entry' });
    }
    assert.fail('Unexpected ' + u.href);
  });
  assert.match((await visit('/')).data.toString(), /Playlist transfer/);
  assert.equal((await visit('/.env')).status, 404);
  assert.equal((await visit('/api/state')).data.accounts.spotify.name, null);
  assert.equal((await visit('/api/jobs', { method: 'POST', body: { source } })).status, 401);
  assert.equal(
    (
      await visit('/api/setup/spotify', {
        method: 'POST',
        requestOrigin: 'https://unrelated.example',
      })
    ).status,
    403,
  );
  for (const p of ['spotify', 'youtube']) {
    const setup = await visit('/api/setup/' + p, {
      method: 'POST',
      body: { client_id: 'id', client_secret: 'secret' },
    });
    assert.equal(setup.status, 200);
    const { headers } = await visit('/auth/' + p);
    const auth = new URL(headers.Location),
      state = auth.searchParams.get('state');
    assert.equal(auth.searchParams.get('redirect_uri'), origin + '/auth/' + p + '/callback');
    assert.ok(state);
    assert.match(
      (await other('/auth/' + p + '/callback?code=test&state=' + state)).headers.Location,
      /expired/,
    );
    assert.equal(
      (await visit('/auth/' + p + '/callback?code=test&state=' + state)).headers.Location,
      '/',
    );
    assert.match(
      (await visit('/auth/' + p + '/callback?code=test&state=' + state)).headers.Location,
      /expired/,
    );
  }
  assert.match(tokenCalls[0].auth, /^Basic /);
  assert.equal(tokenCalls[1].body.get('client_secret'), 'secret');
  const options = await visit('/api/playlists');
  assert.deepEqual(options.data.items, [{ id: source, name: 'My mix', total: 1 }]);
  const start = await visit('/api/jobs', { method: 'POST', body: { source } });
  assert.equal(start.status, 201);
  let job;
  for (let i = 0; i < 30; i++) {
    job = (await visit('/api/state')).data.jobs[0];
    if (job.status === 'waiting') break;
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(job.status, 'waiting');
  assert.ok(job.retry_at > Date.now());
  const repeated = await visit('/api/jobs', { method: 'POST', body: { source } });
  assert.equal(repeated.data.id, job.id);
  const afterReset = job.retry_at + 1;
  t.mock.method(Date, 'now', () => afterReset);
  wake();
  for (let i = 0; i < 30; i++) {
    job = (await visit('/api/state')).data.jobs[0];
    if (job.status === 'complete') break;
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(job.status, 'complete');
  assert.equal(job.added, 1);
  assert.equal(job.parts[0].playlist, 'dest');
  assert.deepEqual(inserted, ['video']);
  assert.deepEqual((await other('/api/state')).data.jobs, []);
  assert.equal((await other('/api/jobs/' + job.id + '/skipped')).status, 404);
});
