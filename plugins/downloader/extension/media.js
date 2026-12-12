// What a page plays: tells videos and their playlists from other answers.
// Shared by the background script and the tests.

const STREAM_EXT = /\.(m3u8|mpd)$/i;
const VIDEO_EXT = /\.(mp4|webm|mkv|mov|m4v|ogv|avi|flv)$/i;
const AUDIO_EXT = /\.(mp3|m4a|ogg|oga|opus|flac|wav|aac)$/i;
// Links on a page that lead to files.
const FILE_EXT = /\.(zip|7z|rar|tar|gz|tgz|xz|bz2|zst|iso|img|exe|msi|msix|apk|deb|rpm|appimage|dmg|jar|pdf|docx?|xlsx?|pptx?|odt|ods|epub|fb2|djvu|torrent|csv)$/i;
const SMALLEST = 100 * 1024;

/** `https://site.example` of a link, "" when it is none. */
function originOf(url) {
  try {
    const u = new URL(url);
    return /^https?:$/.test(u.protocol) ? u.origin : "";
  } catch {
    return "";
  }
}

/** Height a playlist names, as `video_1080.m3u8` or `720p/index.m3u8`; 0 if none. */
function heightOf(url) {
  const path = pathOf(url);
  const m = /(?:_(\d{3,4})p?|-(\d{3,4})p)\.(?:m3u8|mpd)$/i.exec(path) ?? /\/(\d{3,4})p\/[^/]+\.(?:m3u8|mpd)$/i.exec(path);
  const h = Number(m?.[1] ?? m?.[2]);
  return h >= 144 && h <= 4320 ? h : 0;
}

/** The playlist of the best quality: by the height its name tells, else the newest. */
function highest(list) {
  return list.reduce((best, m) => (best && heightOf(best.url) >= heightOf(m.url) ? best : m), undefined);
}

function pathOf(url) {
  try {
    return new URL(url).pathname;
  } catch {
    return "";
  }
}

/** "stream", "video", "audio" or null. `type`: how the browser asked for it. */
function classify(url, type, contentType) {
  const path = pathOf(url);
  const mime = (contentType ?? "").split(";")[0].trim().toLowerCase();
  if (!/^https?:/i.test(url)) return null;
  if (STREAM_EXT.test(path) || mime.includes("mpegurl") || mime === "application/dash+xml") return "stream";
  // Players load their pieces as data; only what a tag loads is a whole file.
  if (type !== "media" || mime === "video/mp2t") return null;
  if (mime.startsWith("video/") || VIDEO_EXT.test(path)) return "video";
  if (mime.startsWith("audio/") || AUDIO_EXT.test(path)) return "audio";
  return null;
}

/** Whole size out of the headers, 0 when not told. */
function sizeOf(headers) {
  const get = (name) => headers?.find((h) => h.name.toLowerCase() === name)?.value ?? "";
  return Number(/\/(\d+)\s*$/.exec(get("content-range"))?.[1] ?? get("content-length")) || 0;
}

/** Adds `item`, newest first; a fresh link to the same thing replaces the old one. */
function addMedia(list, item, most = 40) {
  const key = (m) => {
    const path = pathOf(m.url);
    const named = STREAM_EXT.test(path) || VIDEO_EXT.test(path) || AUDIO_EXT.test(path);
    return named ? m.url.split(/[?#]/)[0] : m.url;
  };
  return [item, ...list.filter((m) => key(m) !== key(item))].slice(0, most);
}

/** Reads an HLS playlist: heights on offer, its parts, length, live or not. */
function readPlaylist(text, base) {
  const out = { heights: [], parts: [], seconds: 0, live: false };
  if (!text.startsWith("#EXTM3U")) return out;
  const lines = text.split(/\r?\n/);
  const full = (uri) => {
    try {
      out.parts.push(new URL(uri, base).href);
    } catch {
      // Not an address.
    }
  };
  let pieces = false;
  lines.forEach((line, i) => {
    if (line.startsWith("#EXT-X-STREAM-INF:")) {
      const height = Number(/RESOLUTION=\d+x(\d+)/i.exec(line)?.[1]);
      if (height && !out.heights.includes(height)) out.heights.push(height);
      const uri = lines.slice(i + 1).find((l) => l && !l.startsWith("#"));
      if (uri) full(uri);
    } else if (line.startsWith("#EXT-X-MEDIA:")) {
      const uri = /URI="([^"]+)"/i.exec(line)?.[1];
      if (uri) full(uri);
    } else if (line.startsWith("#EXTINF:")) {
      pieces = true;
      out.seconds += parseFloat(line.slice(8)) || 0;
    }
  });
  out.live = pieces && !text.includes("#EXT-X-ENDLIST");
  out.heights.sort((a, b) => b - a);
  return out;
}

/** Leaves out the playlists that belong to another one of the list. */
function withoutParts(list) {
  const parts = new Set(list.flatMap((m) => m.parts ?? []));
  return list.filter((m) => !parts.has(m.url));
}

if (typeof module !== "undefined") module.exports = { classify, sizeOf, addMedia, readPlaylist, withoutParts, originOf, heightOf, highest };
