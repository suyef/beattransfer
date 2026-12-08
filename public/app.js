const $ = (selector) => document.querySelector(selector);
const esc = (value) =>
  String(value ?? '').replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c],
  );
const names = { spotify: 'Spotify', youtube: 'YouTube Music' };
const logos = {
  spotify:
    '<svg aria-hidden="true" viewBox="0 0 48 48"><circle cx="24" cy="24" r="24" fill="#16bf58"/><g fill="none" stroke="#fff" stroke-linecap="round"><path d="M10 18c9-3 20-2 28 2" stroke-width="4.3"/><path d="M12 25c7-2.5 17-1.5 24 2" stroke-width="3.6"/><path d="M14 32c6-2 13-1.4 19 1.5" stroke-width="3.1"/></g></svg>',
  youtube:
    '<svg aria-hidden="true" viewBox="0 0 48 48"><circle cx="24" cy="24" r="24" fill="#fa1428"/><circle cx="24" cy="24" r="15" fill="none" stroke="white" stroke-width="2.6"/><path d="m20 16 13 8-13 8z" fill="white"/></svg>',
};
const lock =
  '<svg aria-hidden="true" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="4" y="8" width="12" height="10" rx="2"/><path d="M6.5 8V5a3.5 3.5 0 0 1 7 0v3m-3.5 4v3"/></svg>';
const serviceURL = (id) => 'https://open.spotify.com/playlist/' + encodeURIComponent(id);
let state,
  playlists = [],
  selected = '',
  nextPage = 0,
  listLoaded = false,
  listBusy = false;
let pendingStart = false,
  lastJob = null;
const dialog = $('#dialog');

async function api(path, data) {
  const res = await fetch(
    path,
    data === undefined
      ? {}
      : {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(data),
        },
  );
  const result = await res.json();
  if (!res.ok) throw new Error(result.error || 'Please try again.');
  return result;
}
function notice(message = '') {
  $('#notice').textContent = message;
  $('#notice').hidden = !message;
}
function modal(title, body) {
  $('#dialog-title').textContent = title;
  $('#dialog-body').innerHTML = body;
  if (!dialog.open) dialog.showModal();
}
function steps(index) {
  return (
    '<ol class="stages" aria-label="Transfer steps">' +
    ['Connect accounts', 'Select playlist', 'Transfer']
      .map(
        (s, i) =>
          '<li class="stage ' +
          (i === index ? 'active' : i < index ? 'done' : '') +
          '"' +
          (i === index ? ' aria-current="step"' : '') +
          '><i>' +
          (i < index ? '✓' : i + 1) +
          '</i>' +
          s +
          '</li>',
      )
      .join('') +
    '</ol>'
  );
}
function service(p) {
  const name = state.accounts[p].name;
  return (
    '<div class="service"><div class="identity">' +
    logos[p] +
    '<div><h3>' +
    names[p] +
    '</h3><p class="kind">' +
    (p === 'spotify' ? 'Source' : 'Destination') +
    '</p></div></div>' +
    (name ? '<p class="name">✓ Connected as ' + esc(name) + '</p>' : '') +
    '<button class="btn" data-action="connect" data-id="' +
    p +
    '">' +
    (name ? 'Reconnect' : 'Connect') +
    ' ' +
    names[p] +
    '</button>' +
    (state.accounts[p].editable
      ? '<button class="text-btn sub-link" data-action="setup" data-id="' +
        p +
        '">Edit app credentials</button>'
      : '') +
    '</div>'
  );
}
function connectPage() {
  return (
    steps(0) +
    '<div class="inside"><h2>Connect your accounts</h2><p class="lead">Link both music services to get started.</p><div class="service-pair">' +
    service('spotify') +
    '<div class="arrow" aria-hidden="true">→</div>' +
    service('youtube') +
    '</div><div class="actions"><span class="foot-note">' +
    lock +
    'Secure sign-in with each service.</span><button class="primary" data-action="select">Select playlist</button></div></div>'
  );
}
function picker() {
  const p = playlists.find((p) => p.id === selected);
  return (
    steps(1) +
    '<div class="inside"><h2>Select a playlist</h2><p class="lead">Choose a playlist you own or collaborate on in Spotify.</p>' +
    '<label class="field" for="playlist">Spotify playlist</label><select id="playlist"><option value="">' +
    (listBusy ? 'Loading playlists…' : 'Choose a playlist') +
    '</option>' +
    playlists
      .map(
        (p) =>
          '<option value="' +
          esc(p.id) +
          '" ' +
          (p.id === selected ? 'selected' : '') +
          '>' +
          esc(p.name) +
          (p.total != null ? ' · ' + p.total + ' tracks' : '') +
          '</option>',
      )
      .join('') +
    '</select>' +
    (p
      ? '<a class="small" href="' +
        serviceURL(p.id) +
        '" target="_blank" rel="noreferrer">View on Spotify</a>'
      : '') +
    (!playlists.length && listLoaded && nextPage === null
      ? '<p class="empty">No eligible playlists found in this account.</p>'
      : '') +
    (nextPage !== null
      ? '<p class="sub-link"><button class="text-btn" data-action="more" ' +
        (listBusy ? 'disabled' : '') +
        '>' +
        (listLoaded ? 'Load more playlists' : 'Load playlists') +
        '</button></p>'
      : '') +
    '<div class="actions"><button class="text-btn" data-action="accounts">Back to accounts</button><button class="primary" data-action="start" ' +
    (pendingStart ? 'disabled' : '') +
    '>' +
    (pendingStart ? 'Starting…' : 'Start transfer') +
    '</button></div></div>'
  );
}
const labels = {
  running: 'In progress',
  waiting: 'Waiting to retry',
  paused: 'Paused',
  complete: 'Complete',
};
function progressPage(j) {
  const reading = j.stage === 'read';
  const value = reading ? j.loaded : j.cursor;
  return (
    steps(2) +
    '<div class="inside"><h2>' +
    (j.status === 'complete' ? 'Transfer complete' : labels[j.status]) +
    '</h2><div class="report"><h3>' +
    esc(j.name) +
    '</h3>' +
    '<a href="' +
    serviceURL(j.source) +
    '" rel="noreferrer" target="_blank">View source on Spotify</a>' +
    '<progress aria-label="Transfer progress" max="' +
    Math.max(1, j.total) +
    '" value="' +
    (j.status === 'complete' && !j.total ? 1 : value) +
    '"></progress>' +
    '<p>' +
    (reading
      ? 'Reading ' + j.loaded + ' of ' + j.total + ' entries from Spotify.'
      : j.added + ' transferred · ' + j.skipped + ' skipped · ' + j.total + ' total') +
    '</p>' +
    (j.message
      ? '<p class="notice">' +
        esc(j.message) +
        (j.status === 'waiting'
          ? ' Next attempt ' + esc(new Date(j.retry_at).toLocaleString()) + '.'
          : '') +
        '</p>'
      : '') +
    (j.status === 'running'
      ? '<p class="small">You can close this tab. The server will keep working.</p>'
      : '') +
    '<div class="buttons">' +
    j.parts
      .map(
        (part) =>
          '<a class="btn" target="_blank" rel="noreferrer" href="https://music.youtube.com/playlist?list=' +
          encodeURIComponent(part.playlist) +
          '">Open ' +
          (j.parts.length > 1 ? 'part ' + part.num : 'playlist') +
          ' in YouTube Music</a>',
      )
      .join('') +
    (j.skipped
      ? '<button class="btn" data-action="skipped" data-id="' +
        esc(j.id) +
        '">View skipped tracks</button>'
      : '') +
    (j.status === 'paused'
      ? '<button class="primary" data-action="resume" data-id="' +
        esc(j.id) +
        '">Resume transfer</button><button class="btn" data-action="accounts">Reconnect accounts</button>'
      : '') +
    '</div></div><div class="actions"><a class="text-btn" href="#history">Transfer history</a><a class="primary" href="#transfer">New transfer</a></div></div>'
  );
}
function historyPage() {
  return (
    '<div class="inside history"><h2>Your transfers</h2>' +
    (state.jobs.length
      ? '<div class="list">' +
        state.jobs
          .map(
            (j) =>
              '<div class="row"><div><strong>' +
              esc(j.name) +
              '</strong><br><small>' +
              esc(new Date(j.created).toLocaleDateString()) +
              ' · ' +
              labels[j.status] +
              ' · ' +
              j.added +
              ' transferred</small></div><a class="btn" href="#job/' +
              esc(j.id) +
              '">View transfer</a></div>',
          )
          .join('') +
        '</div>'
      : '<p class="empty">Your transfers will appear here once you start moving a playlist.</p><div class="actions"><a class="primary" href="#transfer">Start a transfer</a></div>') +
    '</div>'
  );
}
function render() {
  if (!state) return;
  const route = location.hash.slice(1);
  const history = route === 'history';
  $('#headline').innerHTML = history
    ? 'Transfer<br>history<span>.</span>'
    : 'Playlist<br>Transfer<span>.</span>';
  $('#summary').textContent = history
    ? 'Check progress and revisit your transferred playlists.'
    : 'Move your playlists across playforms; for free, forever.';
  for (const p of ['transfer', 'history']) {
    const active = p === (history ? 'history' : 'transfer');
    if (active) $('#nav-' + p).setAttribute('aria-current', 'page');
    else $('#nav-' + p).removeAttribute('aria-current');
  }
  const job = route.startsWith('job/') && state.jobs.find((j) => j.id === route.slice(4));
  $('#workspace').innerHTML = history
    ? historyPage()
    : job
      ? progressPage(job)
      : route === 'select' && state.accounts.spotify.name && state.accounts.youtube.name
        ? picker()
        : connectPage();
}
function setup(p) {
  const spotify = p === 'spotify',
    c = state.accounts[p];
  const link = spotify
    ? 'https://developer.spotify.com/dashboard'
    : 'https://console.cloud.google.com/apis/credentials';
  const intro = spotify
    ? 'Create a Spotify Web API app and register the redirect URI below.'
    : 'Enable YouTube Data API v3, configure OAuth consent, and create a Web application client with this redirect URI.';
  modal(
    'Set up ' + names[p],
    '<p>' +
      intro +
      '</p><code>' +
      esc(c.callback) +
      '</code><a href="' +
      link +
      '" target="_blank" rel="noreferrer">Open ' +
      (spotify ? 'Spotify Developer Dashboard' : 'Google Cloud Console') +
      '</a>' +
      (state.localSetup
        ? '<form class="setup-form" data-provider="' +
          p +
          '"><label class="field" for="client">Client ID</label><input id="client" name="client_id" required autocomplete="off"><label class="field" for="secret">Client secret</label><input id="secret" type="password" name="client_secret" required autocomplete="off"><p class="form-error" role="alert"></p><button class="primary" type="submit">Save and connect</button></form>'
        : '<p class="work-message">Set ' +
          (spotify ? 'SPOTIFY' : 'GOOGLE') +
          '_CLIENT_ID and ' +
          (spotify ? 'SPOTIFY' : 'GOOGLE') +
          '_CLIENT_SECRET in the server environment, then restart BeatTransfer.</p>'),
  );
}
async function loadPage() {
  if (nextPage === null || listBusy) return;
  listBusy = true;
  render();
  try {
    const result = await api('/api/playlists?offset=' + nextPage);
    playlists.push(...result.items);
    nextPage = result.next;
    listLoaded = true;
  } finally {
    listBusy = false;
    render();
  }
}
async function refresh() {
  state = await api('/api/state');
  render();
}
async function routeChanged() {
  notice();
  render();
  if (location.hash === '#select' && state?.accounts.spotify.name && !listLoaded) await loadPage();
}
window.addEventListener('hashchange', () => routeChanged().catch((e) => notice(e.message)));
document.addEventListener('change', (e) => {
  if (e.target.id === 'playlist') {
    selected = e.target.value;
    render();
  }
});
document.addEventListener('submit', async (e) => {
  if (!e.target.matches('.setup-form')) return;
  e.preventDefault();
  const form = e.target,
    p = form.dataset.provider,
    btn = form.querySelector('button');
  btn.disabled = true;
  try {
    await api('/api/setup/' + p, Object.fromEntries(new FormData(form)));
    form.reset();
    location.assign('/auth/' + p);
  } catch (err) {
    form.querySelector('.form-error').textContent = err.message;
    btn.disabled = false;
  }
});
document.addEventListener('click', async (e) => {
  const btn = e.target.closest('[data-action]');
  if (!btn) return;
  const id = btn.dataset.id;
  try {
    switch (btn.dataset.action) {
      case 'close':
        dialog.close();
        break;
      case 'help':
        modal(
          'Transfer help',
          '<p>Connect both accounts, choose a Spotify playlist, then start the transfer. BeatTransfer creates a private playlist in your YouTube Music library.</p><div class="help-section">Large playlists</div><p>Tracks are matched in order. Progress is saved after each entry. A full destination continues in a numbered playlist, and daily quota pauses resume automatically while the server is running.</p><div class="help-section">Missing tracks</div><p>Local files, podcasts, unavailable entries and uncertain matches appear in the skipped tracks report. YouTube Music displays the videos it recognizes as music.</p>',
        );
        break;
      case 'setup':
        setup(id);
        break;
      case 'connect':
        if (state.accounts[id].configured) location.assign('/auth/' + id);
        else setup(id);
        break;
      case 'accounts':
        location.hash = 'transfer';
        break;
      case 'select':
        if (!state.accounts.spotify.name || !state.accounts.youtube.name) {
          notice(
            'Connect ' +
              ['spotify', 'youtube']
                .filter((p) => !state.accounts[p].name)
                .map((p) => names[p])
                .join(' and ') +
              ' to select a playlist.',
          );
          $(
            '#workspace button[data-id="' +
              (!state.accounts.spotify.name ? 'spotify' : 'youtube') +
              '"]',
          ).focus();
        } else location.hash = 'select';
        break;
      case 'more':
        await loadPage();
        break;
      case 'start':
        if (!selected) {
          notice('Choose a Spotify playlist first.');
          $('#playlist').focus();
          break;
        }
        if (pendingStart) break;
        pendingStart = true;
        render();
        try {
          const job = await api('/api/jobs', { source: selected });
          await refresh();
          location.hash = 'job/' + job.id;
        } finally {
          pendingStart = false;
          render();
        }
        break;
      case 'resume':
        btn.disabled = true;
        await api('/api/jobs/' + id + '/resume', {});
        await refresh();
        break;
      case 'skipped': {
        const rows = await api('/api/jobs/' + id + '/skipped');
        modal(
          'Skipped tracks',
          '<ol>' +
            rows
              .map(
                (r) =>
                  '<li><strong>' +
                  esc(r.title) +
                  '</strong> ' +
                  esc(r.artists.join(', ')) +
                  '<br><span class="small">' +
                  esc(r.reason) +
                  '</span></li>',
              )
              .join('') +
            '</ol>',
        );
        break;
      }
    }
  } catch (err) {
    btn.disabled = false;
    notice(err.message);
  }
});
async function init() {
  try {
    await refresh();
    await routeChanged();
    const message = new URLSearchParams(location.search).get('notice');
    if (message) {
      notice(message);
      history.replaceState(null, '', location.pathname + location.hash);
    }
  } catch (e) {
    notice(e.message);
    $('#workspace').innerHTML =
      '<div class="inside">Could not load the workspace. Reload the page to retry.</div>';
  }
}
await init();
setInterval(async () => {
  if (
    document.hidden ||
    dialog.open ||
    (!location.hash.startsWith('#job/') && location.hash !== '#history')
  )
    return;
  try {
    const fresh = await api('/api/state');
    const signature = JSON.stringify(fresh);
    if (signature !== lastJob) {
      state = fresh;
      lastJob = signature;
      render();
    }
  } catch {
    notice('Connection interrupted. Retrying…');
  }
}, 2200);
