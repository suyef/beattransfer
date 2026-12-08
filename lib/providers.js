const definitions = {
  spotify: {
    env: 'SPOTIFY',
    authorize: 'https://accounts.spotify.com/authorize',
    token: 'https://accounts.spotify.com/api/token',
    api: 'https://api.spotify.com/v1/',
    scope: 'playlist-read-private playlist-read-collaborative user-read-private',
  },
  youtube: {
    env: 'GOOGLE',
    authorize: 'https://accounts.google.com/o/oauth2/v2/auth',
    token: 'https://oauth2.googleapis.com/token',
    api: 'https://www.googleapis.com/youtube/v3/',
    scope: 'https://www.googleapis.com/auth/youtube.force-ssl',
  },
};

export class Problem extends Error {
  constructor(message, status = 400, reason = '', wait = 0) {
    super(message);
    Object.assign(this, { status, reason, wait });
  }
}

function quotaReset() {
  const clock = new Intl.DateTimeFormat('en-GB', {
    timeZone: 'America/Los_Angeles',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  });
  let at = Math.ceil(Date.now() / 60000) * 60000 + 60000;
  while (clock.format(at) !== '00:01') at += 60000;
  return at - Date.now();
}

async function request(url, options, service) {
  let response;
  try {
    response = await fetch(url, { ...options, signal: AbortSignal.timeout(30000) });
  } catch {
    throw new Problem(
      'The service could not be reached. Progress is saved.',
      503,
      'network',
      60000,
    );
  }
  const data = await response.json().catch(() => {
    if (response.ok)
      throw new Problem(
        'The service returned an incomplete response. Progress is saved.',
        503,
        'network',
        60000,
      );
    return {};
  });
  if (response.ok) return data;
  const reason = data.error?.errors?.[0]?.reason || data.error?.status || data.error;
  if (['quotaExceeded', 'dailyLimitExceeded'].includes(reason)) {
    throw new Problem(
      'YouTube’s daily quota is used up. The transfer will resume after the reset.',
      429,
      reason,
      quotaReset(),
    );
  }
  if (response.status === 429 || ['rateLimitExceeded', 'userRateLimitExceeded'].includes(reason)) {
    const delay = Math.max(5, Number(response.headers.get('retry-after')) || 60);
    throw new Problem(
      'The service is limiting requests. The transfer will retry automatically.',
      429,
      reason,
      delay * 1000,
    );
  }
  if (response.status >= 500)
    throw new Problem('The service is temporarily unavailable.', 503, reason, 60000);
  const message =
    data.error?.message || data.error_description || 'The service declined this request.';
  throw new Problem(service + ' — ' + message, response.status, reason);
}

export function services(db, session, origin) {
  function config(provider) {
    const def = definitions[provider];
    const local = db.get(
      'SELECT client_id,client_secret FROM app_keys WHERE session=? AND provider=?',
      session,
      provider,
    );
    const client_id = local?.client_id || process.env[def.env + '_CLIENT_ID'];
    const client_secret = local?.client_secret || process.env[def.env + '_CLIENT_SECRET'];
    return {
      ...def,
      client_id,
      client_secret,
      redirect_uri: origin + '/auth/' + provider + '/callback',
    };
  }
  function configured(p) {
    const c = config(p);
    return Boolean(c.client_id && c.client_secret);
  }
  function account(p) {
    return db.get('SELECT * FROM accounts WHERE session=? AND provider=?', session, p);
  }
  function authorize(p, state) {
    const c = config(p);
    if (!configured(p))
      throw new Problem('Configure the OAuth app before connecting this service.', 503);
    const url = new URL(c.authorize);
    url.search = new URLSearchParams({
      client_id: c.client_id,
      redirect_uri: c.redirect_uri,
      response_type: 'code',
      scope: c.scope,
      state,
      ...(p === 'youtube'
        ? { access_type: 'offline', prompt: 'consent select_account' }
        : { show_dialog: 'true' }),
    });
    return url.href;
  }
  async function exchange(p, fields) {
    const c = config(p);
    const body = new URLSearchParams(fields);
    const headers = {};
    if (p === 'spotify') {
      headers.Authorization =
        'Basic ' + Buffer.from(c.client_id + ':' + c.client_secret).toString('base64');
    } else {
      body.set('client_id', c.client_id);
      body.set('client_secret', c.client_secret);
    }
    return request(c.token, { method: 'POST', headers, body }, p);
  }
  async function call(p, path, query, token, body) {
    const url = new URL(path, definitions[p].api);
    url.search = new URLSearchParams(query);
    const headers = { Authorization: 'Bearer ' + token };
    if (body) headers['Content-Type'] = 'application/json';
    return request(url, { method: body ? 'POST' : 'GET', headers, body: JSON.stringify(body) }, p);
  }
  async function connect(p, code) {
    const tokens = await exchange(p, {
      grant_type: 'authorization_code',
      code,
      redirect_uri: config(p).redirect_uri,
    });
    const me =
      p === 'spotify'
        ? await call(p, 'me', {}, tokens.access_token)
        : (await call(p, 'channels', { part: 'snippet', mine: 'true' }, tokens.access_token))
            .items?.[0];
    if (!me?.id)
      throw new Problem('Create a YouTube channel for this Google account, then reconnect.');
    const current = account(p);
    const identity = me.account_id || me.id;
    const refresh = tokens.refresh_token || (current?.identity === identity && current.refresh);
    if (!refresh) throw new Problem('Reconnect and grant offline access to continue.');
    db.run(
      'INSERT OR REPLACE INTO accounts VALUES (?,?,?,?,?,?,?,?)',
      session,
      p,
      identity,
      me.display_name || me.snippet?.title || me.id,
      tokens.access_token,
      refresh,
      Date.now() + tokens.expires_in * 1000,
      me.id,
    );
  }
  async function api(p, path, query = {}, body) {
    const a = account(p);
    if (!a)
      throw new Problem(
        'Reconnect ' + (p === 'spotify' ? 'Spotify' : 'YouTube Music') + ' to continue.',
        401,
      );
    async function refresh() {
      const key = session + '/' + p + '/' + a.identity;
      if (!refreshes.has(key))
        refreshes.set(
          key,
          (async () => {
            let t;
            try {
              t = await exchange(p, { grant_type: 'refresh_token', refresh_token: a.refresh });
            } catch (e) {
              if (e.reason === 'invalid_grant')
                throw new Problem(
                  'Your authorization expired. Reconnect the same account, then resume.',
                  401,
                );
              throw e;
            }
            db.run(
              'UPDATE accounts SET access=?,refresh=?,expires=? WHERE session=? AND provider=? AND identity=?',
              t.access_token,
              t.refresh_token || a.refresh,
              Date.now() + t.expires_in * 1000,
              session,
              p,
              a.identity,
            );
            return t.access_token;
          })().finally(() => refreshes.delete(key)),
        );
      return refreshes.get(key);
    }
    const token = a.expires < Date.now() + 30000 ? await refresh() : a.access;
    try {
      return await call(p, path, query, token, body);
    } catch (e) {
      if (e.status !== 401) throw e;
      return call(p, path, query, await refresh(), body);
    }
  }
  return { account, configured, authorize, connect, api, config };
}
const refreshes = new Map();

function words(value) {
  return (
    (value || '')
      .replace(/&amp;/g, '&')
      .replace(/&#39;|&quot;/g, ' ')
      .normalize('NFKD')
      .replace(/\p{M}/gu, '')
      .toLowerCase()
      .match(/[\p{L}\p{N}]+/gu) || []
  );
}

export function matchVideo(track, results) {
  const title = words(track.title);
  const artists = JSON.parse(track.artists);
  const versions = [
    'cover',
    'karaoke',
    'remix',
    'live',
    'instrumental',
    'slowed',
    'sped',
    'nightcore',
  ];
  let best = null,
    highest = 0;
  for (const hit of results) {
    const name = words(hit.snippet?.title),
      channel = words(hit.snippet?.channelTitle);
    const coverage = (tokens, available) =>
      tokens.length ? tokens.filter((t) => available.includes(t)).length / tokens.length : 0;
    if (!hit.id?.videoId || coverage(title, name) < 0.85) continue;
    if (!artists.some((a) => coverage(words(a), [...name, ...channel]) === 1)) continue;
    if (
      versions.some(
        (v) => name.includes(v) && !title.includes(v) && !artists.some((a) => words(a).includes(v)),
      )
    )
      continue;
    const score =
      coverage(title, name) +
      (channel.includes('topic') ? 0.5 : 0) +
      (name.includes('official') ? 0.2 : 0);
    if (score > highest) {
      highest = score;
      best = hit.id.videoId;
    }
  }
  return best;
}
