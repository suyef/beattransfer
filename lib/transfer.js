import { matchVideo, Problem } from './providers.js';

export async function advance(db, job, service) {
  const id = job.id;
  function call(provider, expected, path, query, body) {
    if (service.account(provider)?.identity !== expected) {
      throw new Problem(
        'Reconnect the accounts originally used for this transfer, then resume.',
        401,
      );
    }
    return service.api(provider, path, query, body);
  }
  const spotify = (path, query) => call('spotify', job.spotify_user, path, query);
  const youtube = (path, query, body) => call('youtube', job.youtube_user, path, query, body);
  if (job.stage === 'read') {
    const page = await spotify('playlists/' + job.source + '/items', {
      limit: 50,
      offset: job.loaded,
      additional_types: 'track,episode',
    });
    if (page.next && !page.items.length)
      throw new Problem('Spotify returned an empty page. Resume to try again.');
    if (!page.next) {
      const check = await spotify('playlists/' + job.source, { fields: 'snapshot_id' });
      if (check.snapshot_id !== job.snapshot) {
        db.atomic(() => {
          db.run('DELETE FROM tracks WHERE job=?', id);
          db.run('UPDATE jobs SET loaded=0,snapshot=? WHERE id=?', check.snapshot_id, id);
        });
        return;
      }
    }
    db.atomic(() => {
      page.items.forEach((entry, i) => {
        const track = entry?.item || entry?.track;
        const reason = !track
          ? 'Unavailable on Spotify'
          : entry.is_local || track.is_local
            ? 'Local file'
            : track.type !== 'track'
              ? 'Not a music track'
              : null;
        db.run(
          'INSERT INTO tracks (job,pos,title,artists,reason,spotify_id) VALUES (?,?,?,?,?,?)',
          id,
          job.loaded + i,
          track?.name || 'Unavailable track',
          JSON.stringify(track?.artists?.map((a) => a.name) || []),
          reason,
          track?.id ?? null,
        );
      });
      const loaded = job.loaded + page.items.length;
      db.run(
        'UPDATE jobs SET loaded=?,total=?,stage=? WHERE id=?',
        loaded,
        page.next ? page.total : loaded,
        page.next ? 'read' : 'write',
        id,
      );
    });
    return;
  }
  let part = db.get('SELECT * FROM parts WHERE job=? ORDER BY num DESC LIMIT 1', id);
  if (!part) {
    db.run('INSERT INTO parts (job,num) VALUES (?,1)', id);
    part = { num: 1, amount: 0 };
  }
  const complete = job.cursor === job.loaded;
  if (complete && part.playlist) {
    db.run("UPDATE jobs SET status='complete',message='' WHERE id=?", id);
    return;
  }
  const track = db.get('SELECT * FROM tracks WHERE job=? AND pos=?', id, job.cursor);
  function skip(reason) {
    db.atomic(() => {
      db.run('UPDATE tracks SET reason=?,writing=0 WHERE job=? AND pos=?', reason, id, job.cursor);
      db.run('UPDATE jobs SET cursor=cursor+1,skipped=skipped+1 WHERE id=?', id);
    });
  }
  if (track?.reason) {
    skip(track.reason);
    return;
  }
  if (track && !track.video) {
    const previous =
      track.spotify_id &&
      db.get(
        'SELECT video FROM tracks WHERE job=? AND spotify_id=? AND video IS NOT NULL AND reason IS NULL LIMIT 1',
        id,
        track.spotify_id,
      );
    track.video = previous?.video;
    if (!track.video) {
      const hits = await youtube('search', {
        part: 'snippet',
        type: 'video',
        videoCategoryId: '10',
        q: track.title + ' ' + JSON.parse(track.artists).join(' '),
        maxResults: 8,
      });
      track.video = matchVideo(track, hits.items || []);
    }
    if (!track.video) {
      skip('No confident music match');
      return;
    }
    db.run('UPDATE tracks SET video=? WHERE job=? AND pos=?', track.video, id, job.cursor);
  }
  if (!part.playlist) {
    const marker = 'BeatTransfer ' + id + ' / ' + part.num;
    // A failed response can follow a successful remote write. Recover its ID first.
    if (part.creating) {
      let pageToken = '';
      do {
        const page = await youtube('playlists', {
          part: 'snippet',
          mine: true,
          maxResults: 50,
          pageToken,
        });
        part.playlist = page.items.find((p) => p.snippet.description === marker)?.id;
        pageToken = page.nextPageToken;
      } while (pageToken && !part.playlist);
    }
    if (!part.playlist) {
      db.run('UPDATE parts SET creating=1 WHERE job=? AND num=?', id, part.num);
      const suffix = part.num === 1 ? '' : ' (Part ' + part.num + ')';
      const name = job.name.replace(/[<>]/g, '').trim() || 'Spotify playlist';
      const title =
        Array.from(name)
          .slice(0, 140 - suffix.length)
          .join('') + suffix;
      part.playlist = (
        await youtube(
          'playlists',
          { part: 'snippet,status' },
          { snippet: { title, description: marker }, status: { privacyStatus: 'private' } },
        )
      ).id;
    }
    db.run(
      'UPDATE parts SET playlist=?,creating=0 WHERE job=? AND num=?',
      part.playlist,
      id,
      part.num,
    );
    return;
  }
  function added() {
    db.atomic(() => {
      db.run('UPDATE tracks SET writing=0 WHERE job=? AND pos=?', id, job.cursor);
      db.run('UPDATE parts SET amount=amount+1 WHERE job=? AND num=?', id, part.num);
      db.run('UPDATE jobs SET cursor=cursor+1,added=added+1 WHERE id=?', id);
    });
  }
  if (track.writing) {
    const detail = await youtube('playlists', { part: 'contentDetails', id: part.playlist });
    const count = detail.items[0]?.contentDetails.itemCount;
    if (count === part.amount + 1) {
      let pageToken = '';
      do {
        const page = await youtube('playlistItems', {
          part: 'snippet',
          playlistId: part.playlist,
          videoId: track.video,
          maxResults: 50,
          pageToken,
        });
        if (page.items.some((i) => i.snippet.position === part.amount)) {
          added();
          return;
        }
        pageToken = page.nextPageToken;
      } while (pageToken);
    }
    if (count !== part.amount)
      throw new Problem(
        'The destination playlist changed. Restore its previous order and contents, then resume.',
      );
  }
  db.run('UPDATE tracks SET writing=1 WHERE job=? AND pos=?', id, job.cursor);
  try {
    await youtube(
      'playlistItems',
      { part: 'snippet' },
      {
        snippet: {
          playlistId: part.playlist,
          resourceId: { kind: 'youtube#video', videoId: track.video },
        },
      },
    );
  } catch (e) {
    if (e.reason === 'playlistContainsMaximumNumberOfVideos') {
      db.atomic(() => {
        db.run('UPDATE tracks SET writing=0 WHERE job=? AND pos=?', id, job.cursor);
        db.run('INSERT INTO parts (job,num) VALUES (?,?)', id, part.num + 1);
      });
      return;
    }
    if (['videoNotFound', 'videoUnavailable'].includes(e.reason)) {
      skip('Video unavailable on YouTube');
      return;
    }
    if (e.status && e.status < 500)
      db.run('UPDATE tracks SET writing=0 WHERE job=? AND pos=?', id, job.cursor);
    throw e;
  }
  added();
}
