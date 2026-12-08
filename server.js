import { createServer } from 'node:http';
import { randomBytes, randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { openStore } from './lib/store.js';
import { services, Problem } from './lib/providers.js';
import { advance } from './lib/transfer.js';

process.umask(0o077);
const origin = new URL(process.env.APP_ORIGIN || 'http://127.0.0.1:' + (process.env.PORT || 3000))
  .origin;
const db = openStore(process.env.DATA_FILE || '.data/beattransfer.sqlite');
const active = new Set();
const providers = ['spotify', 'youtube'];
const files = new Map(
  Object.entries({
    '/': 'text/html',
    '/app.js': 'text/javascript',
    '/style.css': 'text/css',
    '/mixtapes.webp': 'image/webp',
    '/display.otf': 'font/otf',
    '/favicon.svg': 'image/svg+xml',
    '/FONT-LICENSE.txt': 'text/plain',
  }),
);
function jobsFor(session) {
  return db
    .all(
      'SELECT id,source,name,stage,status,loaded,total,cursor,added,skipped,retry_at,message,created FROM jobs WHERE session=? ORDER BY created DESC',
      session,
    )
    .map((j) => ({
      ...j,
      parts: db.all(
        'SELECT num,playlist FROM parts WHERE job=? AND playlist IS NOT NULL ORDER BY num',
        j.id,
      ),
    }));
}
async function run(id) {
  if (active.has(id)) return;
  active.add(id);
  try {
    while (true) {
      const job = db.get(
        "SELECT * FROM jobs WHERE id=? AND status='running' AND retry_at<=?",
        id,
        Date.now(),
      );
      if (!job) break;
      await advance(db, job, services(db, job.session, origin));
      await new Promise((resolve) => setImmediate(resolve));
    }
  } catch (e) {
    db.run(
      'UPDATE jobs SET status=?,retry_at=?,message=? WHERE id=?',
      e.wait ? 'waiting' : 'paused',
      e.wait ? Date.now() + e.wait : 0,
      e instanceof Problem
        ? e.message
        : 'An unexpected response interrupted the transfer. Resume to try again.',
      id,
    );
  } finally {
    active.delete(id);
  }
}
export function wake() {
  db.run(
    "UPDATE jobs SET status='running',message='' WHERE status='waiting' AND retry_at<=?",
    Date.now(),
  );
  for (const j of db.all("SELECT id FROM jobs WHERE status='running'")) void run(j.id);
}

async function payload(req) {
  let data = '';
  for await (const chunk of req) {
    data += chunk;
    if (data.length > 4096) throw new Problem('Request is too large.', 413);
  }
  try {
    return JSON.parse(data || '{}');
  } catch {
    throw new Problem('Invalid request.');
  }
}
export const server = createServer(async (req, res) => {
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('X-Content-Type-Options', 'nosniff');
  res.setHeader('Referrer-Policy', 'no-referrer');
  res.setHeader(
    'Content-Security-Policy',
    "default-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'",
  );
  const json = (data, status = 200) => {
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(data));
  };
  const redirect = (to) => {
    res.writeHead(303, { Location: to });
    res.end();
  };
  try {
    const url = new URL(req.url, origin);
    const path = url.pathname;
    if (req.method === 'GET' && files.has(path)) {
      const bytes = await readFile(
        new URL('./public' + (path === '/' ? '/index.html' : path), import.meta.url),
      );
      res.writeHead(200, { 'Content-Type': files.get(path) });
      res.end(bytes);
      return;
    }
    if (!path.startsWith('/api/') && !path.startsWith('/auth/'))
      throw new Problem('Page not found.', 404);
    if (req.method === 'POST' && req.headers.origin !== origin)
      throw new Problem('Open BeatTransfer at ' + origin + ' to continue.', 403);
    let session = /(?:^|; )bt_session=([a-f0-9]{64})(?:;|$)/.exec(req.headers.cookie || '')?.[1];
    if (!session || !db.get('SELECT id FROM sessions WHERE id=?', session)) {
      session = randomBytes(32).toString('hex');
      db.run('INSERT INTO sessions VALUES (?)', session);
      res.setHeader(
        'Set-Cookie',
        'bt_session=' +
          session +
          '; HttpOnly; SameSite=Lax; Path=/; Max-Age=31536000' +
          (origin.startsWith('https:') ? '; Secure' : ''),
      );
    }
    const svc = services(db, session, origin);
    const localSetup =
      new URL(origin).hostname === '127.0.0.1' && req.socket.remoteAddress === '127.0.0.1';
    if (path === '/api/state' && req.method === 'GET') {
      const accounts = Object.fromEntries(
        providers.map((p) => [
          p,
          {
            name: svc.account(p)?.name || null,
            configured: svc.configured(p),
            callback: svc.config(p).redirect_uri,
            editable:
              localSetup &&
              Boolean(db.get('SELECT 1 FROM app_keys WHERE session=? AND provider=?', session, p)),
          },
        ]),
      );
      return json({ accounts, jobs: jobsFor(session), localSetup });
    }
    const setup = /^\/api\/setup\/(spotify|youtube)$/.exec(path);
    if (setup && req.method === 'POST') {
      if (!localSetup) throw new Problem('Configure credentials on the server.', 403);
      const { client_id, client_secret } = await payload(req);
      if (
        ![client_id, client_secret].every(
          (v) => typeof v === 'string' && v.trim().length && v.length <= 1024,
        )
      )
        throw new Problem('Enter the client ID and client secret.');
      db.run(
        'INSERT OR REPLACE INTO app_keys VALUES (?,?,?,?)',
        session,
        setup[1],
        client_id.trim(),
        client_secret.trim(),
      );
      return json({ ready: true });
    }
    const auth = /^\/auth\/(spotify|youtube)(\/callback)?$/.exec(path);
    if (auth && req.method === 'GET') {
      const p = auth[1];
      if (!auth[2]) {
        if (req.headers.host !== new URL(origin).host) return redirect(origin + path);
        const state = randomBytes(32).toString('hex');
        db.run('DELETE FROM pending_auth WHERE expires<?', Date.now());
        db.run('INSERT INTO pending_auth VALUES (?,?,?,?)', state, session, p, Date.now() + 600000);
        return redirect(svc.authorize(p, state));
      }
      const valid = db.run(
        'DELETE FROM pending_auth WHERE session=? AND provider=? AND state=? AND expires>?',
        session,
        p,
        url.searchParams.get('state'),
        Date.now(),
      ).changes;
      if (!valid)
        return redirect(
          '/?notice=' + encodeURIComponent('This sign-in link expired. Connect again.'),
        );
      if (!url.searchParams.get('code'))
        return redirect(
          '/?notice=' + encodeURIComponent('Sign-in was cancelled. You can reconnect anytime.'),
        );
      try {
        await svc.connect(p, url.searchParams.get('code'));
        return redirect('/');
      } catch (e) {
        return redirect(
          '/?notice=' +
            encodeURIComponent(
              e instanceof Problem ? e.message : 'Sign-in failed. Please reconnect.',
            ),
        );
      }
    }
    if (path === '/api/playlists' && req.method === 'GET') {
      const offset = Number(url.searchParams.get('offset') || 0);
      if (!Number.isSafeInteger(offset) || offset < 0) throw new Problem('Invalid page.');
      const page = await svc.api('spotify', 'me/playlists', { limit: 50, offset });
      const me = svc.account('spotify').profile_id || svc.account('spotify').identity;
      return json({
        items: page.items
          .filter((p) => p && (p.owner?.id === me || p.collaborative))
          .map((p) => ({
            id: p.id,
            name: p.name,
            total: p.items?.total ?? p.tracks?.total ?? null,
          })),
        next: page.next && page.items.length ? offset + page.items.length : null,
      });
    }
    if (path === '/api/jobs' && req.method === 'POST') {
      const { source } = await payload(req);
      if (typeof source !== 'string' || !/^[A-Za-z0-9]{22}$/.test(source))
        throw new Problem('Choose a Spotify playlist.');
      const accounts = providers.map((p) => svc.account(p)?.identity);
      if (accounts.some((a) => !a)) throw new Problem('Connect both accounts first.', 401);
      const existing = () =>
        db.get(
          "SELECT id FROM jobs WHERE session=? AND source=? AND status!='complete'",
          session,
          source,
        );
      if (existing()) return json(existing());
      const info = await svc.api('spotify', 'playlists/' + source, {
        fields: 'id,name,snapshot_id,items(total),owner(id),collaborative',
      });
      if (existing()) return json(existing());
      const id = randomUUID();
      db.run(
        "INSERT INTO jobs (id,session,source,spotify_user,youtube_user,name,snapshot,total,status,created) VALUES (?,?,?,?,?,?,?,?,'running',?)",
        id,
        session,
        source,
        ...accounts,
        info.name,
        info.snapshot_id,
        info.items?.total ?? 0,
        Date.now(),
      );
      void run(id);
      return json({ id }, 201);
    }
    const action = /^\/api\/jobs\/([\w-]+)\/(resume|skipped)$/.exec(path);
    if (action) {
      const job = db.get('SELECT * FROM jobs WHERE id=? AND session=?', action[1], session);
      if (!job) throw new Problem('Transfer not found.', 404);
      if (action[2] === 'resume' && req.method === 'POST') {
        if (job.status === 'paused') {
          db.run("UPDATE jobs SET status='running',retry_at=0,message='' WHERE id=?", job.id);
          void run(job.id);
        }
        return json({ id: job.id });
      }
      if (action[2] === 'skipped' && req.method === 'GET') {
        const rows = db.all(
          'SELECT pos,title,artists,reason FROM tracks WHERE job=? AND reason IS NOT NULL AND pos<? ORDER BY pos',
          job.id,
          job.cursor,
        );
        return json(rows.map((row) => ({ ...row, artists: JSON.parse(row.artists) })));
      }
    }
    throw new Problem('Page not found.', 404);
  } catch (e) {
    json(
      { error: e instanceof Problem ? e.message : 'The request could not be completed.' },
      e instanceof Problem ? e.status : 500,
    );
  }
});
if (import.meta.main) {
  server.listen(
    Number(process.env.PORT || new URL(origin).port || 3000),
    process.env.HOST || '127.0.0.1',
    () => {
      setInterval(wake, 5000).unref();
      wake();
      console.log('BeatTransfer is ready at ' + origin);
    },
  );
}
