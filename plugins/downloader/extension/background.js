// Hands links over to FolderFox through native messaging.

// Firefox loads media.js before this file, see the manifest.
if (typeof importScripts === "function") importScripts("media.js");

const api = globalThis.browser ?? chrome;
const HOST = "io.github.kitsuneorg.folderfox";
const text = (id) => api.i18n.getMessage(id);
const isLink = (url) => /^(https?|ftp):\/\//i.test(url ?? "") || /^magnet:\?/i.test(url ?? "");

async function cookiesFor(...urls) {
  const { cookies } = await api.storage.local.get({ cookies: false });
  if (!cookies || !api.cookies) return [];
  try {
    const web = [...new Set(urls)].filter((url) => /^https?:/i.test(url ?? ""));
    const all = (await Promise.all(web.map((url) => api.cookies.getAll({ url })))).flat();
    return all.map(({ domain, hostOnly, path, secure, expirationDate, name, value }) =>
      ({ domain, hostOnly, path, secure, expirationDate: expirationDate ?? 0, name, value }));
  } catch {
    return [];
  }
}

/** Throws when FolderFox cannot be reached. */
async function sendAll(wanted) {
  const links = [];
  for (const { url, kind, referer, name, stream, quality } of wanted) {
    if (!isLink(url)) throw new Error("not a link");
    const cookies = await cookiesFor(url, stream);
    links.push({ url, kind, agent: navigator.userAgent, referer, name, stream, quality, cookies });
  }
  const reply = await api.runtime.sendNativeMessage(HOST, { type: "add", links });
  freshen(reply);
  if (!reply?.ok) throw new Error(reply?.error ?? "no answer");
}

/**
 * The plugin was updated and has put out the new extension: the browser loads
 * it only when asked (a reload from the extension itself loses an unpacked
 * one), so the badge and the popup tell to.
 */
async function freshen(reply) {
  const theirs = reply?.version;
  if (!theirs) return;
  const newer = theirs === api.runtime.getManifest().version ? "" : theirs;
  await api.storage.local.set({ newer });
  await showNewer(newer);
}

async function showNewer(newer) {
  if (newer) await api.action.setBadgeBackgroundColor({ color: "#1565c0" });
  await api.action.setBadgeText({ text: newer ? "↑" : "" });
  await api.action.setTitle({ title: newer ? api.i18n.getMessage("newer", [newer]) : text("name") });
}

api.storage.local.get({ newer: "" }).then(({ newer }) => {
  // Loaded since: the note is over.
  if (newer === api.runtime.getManifest().version) freshen({ version: newer });
  else if (newer) showNewer(newer);
});

/** Asks the plugin for its version now and then. */
async function hello() {
  const { helloAt } = await api.storage.local.get({ helloAt: 0 });
  if (Date.now() - helloAt < 3600_000) return;
  await api.storage.local.set({ helloAt: Date.now() });
  try {
    freshen(await api.runtime.sendNativeMessage(HOST, { type: "hello" }));
  } catch {
    // The browser is not connected to FolderFox.
  }
}
api.runtime.onStartup.addListener(hello);
hello();

const send = (url, kind, extra = {}) => sendAll([{ url, kind, ...extra }]);

async function badge(good) {
  await api.action.setBadgeBackgroundColor({ color: good ? "#2e7d32" : "#b3261e" });
  await api.action.setBadgeText({ text: good ? "+" : "!" });
  setTimeout(() => api.storage.local.get({ newer: "" }).then(({ newer }) => showNewer(newer)), 2500);
}

const sendAndShow = (...args) => send(...args).then(() => badge(true), () => badge(false));

api.runtime.onInstalled.addListener(async () => {
  await api.contextMenus.removeAll();
  const add = (id, title, contexts) => api.contextMenus.create({ id, title: text(title), contexts });
  add("link", "menuLink", ["link"]);
  add("media", "menuMedia", ["image", "video", "audio"]);
  add("video", "menuVideo", ["page"]);
  add("audio", "menuAudio", ["page"]);
  add("pictures", "menuPictures", ["page"]);
  add("account", "menuAccount", ["page"]);
});

api.contextMenus.onClicked.addListener((info, tab) => {
  const referer = info.frameUrl || info.pageUrl || tab?.url || "";
  if (info.menuItemId === "link") sendAndShow(info.linkUrl, "auto", { referer });
  // Players build their video out of pieces: then the page is what to send.
  else if (info.menuItemId === "media" && /^https?:/i.test(info.srcUrl ?? "")) sendAndShow(info.srcUrl, "file", { referer });
  else if (info.menuItemId === "media") sendAndShow(info.pageUrl, "video");
  else sendAndShow(info.pageUrl, info.menuItemId);
});

async function onDownload(item) {
  const { intercept, megabytes } = await api.storage.local.get({ intercept: false, megabytes: 1 });
  const url = item.finalUrl || item.url;
  const size = Math.max(item.fileSize ?? -1, item.totalBytes ?? -1);
  if (!intercept || item.incognito || item.byExtensionId || item.state !== "in_progress") return;
  if (!/^https?:/i.test(url) || (size >= 0 && size < megabytes * 1024 * 1024)) return;
  // An old entry of the list, shown again when the browser starts.
  if (Date.now() - Date.parse(item.startTime) > 60_000) return;
  try {
    await api.downloads.pause(item.id);
  } catch {
    return; // Already complete.
  }
  try {
    const name = (item.filename ?? "").split(/[\\/]/).pop();
    await send(url, "file", { referer: item.referrer ?? "", name });
    await api.downloads.cancel(item.id);
    await api.downloads.erase({ id: item.id });
    badge(true);
  } catch {
    // The browser finishes it itself.
    api.downloads.resume(item.id).catch(() => {});
    badge(false);
  }
}

let listening = false;
function listen() {
  if (listening || !api.downloads) return;
  listening = true;
  api.downloads.onCreated.addListener(onDownload);
}
listen();
api.permissions.onAdded.addListener(listen);

// ---- What the pages play, when one of the two options is on ----

const memory = new Map();
const key = (tab) => `media:${tab}`;

async function mediaOf(tab) {
  if (!api.storage.session) return memory.get(tab) ?? [];
  return (await api.storage.session.get({ [key(tab)]: [] }))[key(tab)];
}

async function keepMedia(tab, list) {
  if (!api.storage.session) memory.set(tab, list);
  else if (list.length) await api.storage.session.set({ [key(tab)]: list });
  else await api.storage.session.remove(key(tab));
}

// One change after the other, else two answers at once lose one.
let turn = Promise.resolve();
const inTurn = (work) => (turn = turn.then(work).catch(() => {}));

function onAnswer(details) {
  if (details.statusCode >= 400) return;
  const type = details.responseHeaders?.find((h) => h.name.toLowerCase() === "content-type")?.value;
  const kind = classify(details.url, details.type, type);
  const size = kind === "stream" ? 0 : sizeOf(details.responseHeaders);
  if (!kind || (size > 0 && size < SMALLEST)) return;
  const item = { url: details.url, kind, size, frame: details.tabId < 0 ? 0 : details.frameId };
  const keep = (tab) => inTurn(async () => keepMedia(tab, addMedia(await mediaOf(tab), item)));
  if (details.tabId >= 0) return keep(details.tabId);
  // Asked by a service worker of the site (Fansly and other Angular sites
  // send all their requests through one): it belongs to the tabs of the site.
  const origin = originOf(details.initiator ?? details.documentUrl ?? details.originUrl);
  if (origin) api.tabs.query({ url: `${origin}/*` }).then((tabs) => tabs.forEach((t) => keep(t.id)), () => {});
}

function onNewPage(details) {
  inTurn(() => keepMedia(details.tabId, []));
}

let watching = false;
async function watch() {
  const { media, button } = await api.storage.local.get({ media: false, button: false });
  const allowed = await api.permissions.contains({ origins: ["<all_urls>"] });
  const on = (media || button) && allowed && !!api.webRequest;
  if (on && !watching) {
    const all = { urls: ["<all_urls>"] };
    api.webRequest.onBeforeRequest.addListener(onNewPage, { ...all, types: ["main_frame"] });
    api.webRequest.onResponseStarted.addListener(onAnswer, { ...all, types: ["media", "xmlhttprequest", "other"] }, ["responseHeaders"]);
  } else if (!on && watching) {
    api.webRequest?.onBeforeRequest.removeListener(onNewPage);
    api.webRequest?.onResponseStarted.removeListener(onAnswer);
  }
  watching = on;
  const there = (await api.scripting.getRegisteredContentScripts({ ids: ["button"] })).length > 0;
  const wanted = button && allowed;
  if (wanted && !there) {
    await api.scripting.registerContentScripts([
      { id: "button", js: ["button.js"], matches: ["<all_urls>"], allFrames: true, runAt: "document_idle" },
    ]);
  } else if (!wanted && there) {
    await api.scripting.unregisterContentScripts({ ids: ["button"] });
  }
}

const rewatch = () => inTurn(watch);
// A worker is woken by an event only when it listens right from its start.
if (api.webRequest) {
  const all = { urls: ["<all_urls>"] };
  api.webRequest.onBeforeRequest.addListener(onNewPage, { ...all, types: ["main_frame"] });
  api.webRequest.onResponseStarted.addListener(onAnswer, { ...all, types: ["media", "xmlhttprequest", "other"] }, ["responseHeaders"]);
  watching = true;
}
rewatch();
api.permissions.onAdded.addListener(rewatch);
api.permissions.onRemoved.addListener(rewatch);
api.storage.local.onChanged.addListener(rewatch);
api.tabs.onRemoved.addListener((tab) => inTurn(() => keepMedia(tab, [])));

/** Adds what a playlist says about itself. */
async function describe(item) {
  if (item.kind !== "stream") return item;
  try {
    const resp = await fetch(item.url, { credentials: "include", signal: AbortSignal.timeout(4000) });
    const body = await resp.text();
    return body.length > 2_000_000 ? item : { ...item, ...readPlaylist(body, item.url) };
  } catch {
    return item;
  }
}

async function listMedia(tab) {
  return withoutParts(await Promise.all((await mediaOf(tab)).map(describe)));
}

const plain = (title) => (title ?? "").replace(/\s+/g, " ").trim().slice(0, 150);

/** The button over a video was pressed. */
// A page of one video; any other page may be a feed of many.
const ONE_VIDEO = /[?&]v=|\/(?:status|post|posts|video|videos|reel|reels|shorts|clip|clips|embed|v)\/[^/]+/i;

async function grab({ src, link, quality }, sender) {
  const page = sender.url;
  if (!/^https?:/i.test(page ?? "")) throw new Error("no page");
  const name = plain(sender.tab.title);
  quality = /^(audio|\d{3,4})$/.test(quality ?? "") ? quality : "";
  // The card of a feed knows its video; the same site only.
  const own = /^https?:/i.test(link ?? "") && originOf(link) === originOf(page) ? link : "";
  if (/^https?:/i.test(src) && classify(src, "media", "video/mp4") === "video") {
    // The page must not choose another kind of file.
    const ext = VIDEO_EXT.exec(pathOf(src))?.[1] ?? "mp4";
    return send(src, "file", { referer: page, name: name ? `${name}.${ext}` : "" });
  }
  // Players feed a video in pieces: their list is what to load.
  const streams = (await listMedia(sender.tab.id)).filter((m) => m.kind === "stream");
  const here = streams.filter((m) => m.frame === sender.frameId);
  const best = (list) => list.find((m) => m.heights?.length) ?? highest(list);
  const stream = best(here.length ? here : streams)?.url ?? "";
  if (own) return send(own, "video", { referer: page, quality });
  // Given a feed, yt-dlp takes every video of it: then only what plays.
  if (!ONE_VIDEO.test(page) && stream) return send(stream, "video", { referer: page, name, stream, quality });
  return send(page, "video", { referer: page, name, stream, quality });
}

api.runtime.onMessage.addListener((msg, sender, reply) => {
  if (sender.id !== api.runtime.id) return false;
  const answer = (work) => {
    work.then((more) => reply({ ok: true, ...more }), (e) => reply({ ok: false, error: String(e) }));
    return true;
  };
  // Scripts in pages may only do this one thing.
  if (msg?.type === "grab" && sender.tab) return answer(grab(msg, sender));
  if (!sender.url?.startsWith(api.runtime.getURL(""))) return false;
  if (msg?.type === "page") return answer(send(msg.url, msg.kind));
  if (msg?.type === "links") return answer(sendAll(msg.links));
  if (msg?.type === "media") return answer(listMedia(msg.tab).then((list) => ({ list })));
  return false;
});
