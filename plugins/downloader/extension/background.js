// Hands links over to FolderFox through native messaging.

const api = globalThis.browser ?? chrome;
const HOST = "io.github.kitsuneorg.folderfox";
const text = (id) => api.i18n.getMessage(id);
const isLink = (url) => /^(https?|ftp):\/\//i.test(url ?? "") || /^magnet:\?/i.test(url ?? "");

async function cookiesFor(url) {
  const { cookies } = await api.storage.local.get({ cookies: false });
  if (!cookies || !/^https?:/i.test(url) || !api.cookies) return [];
  try {
    const all = await api.cookies.getAll({ url });
    return all.map(({ domain, hostOnly, path, secure, expirationDate, name, value }) =>
      ({ domain, hostOnly, path, secure, expirationDate: expirationDate ?? 0, name, value }));
  } catch {
    return [];
  }
}

/** Throws when FolderFox cannot be reached. */
async function send(url, kind, extra = {}) {
  if (!isLink(url)) throw new Error("not a link");
  const link = { url, kind, agent: navigator.userAgent, ...extra, cookies: await cookiesFor(url) };
  const reply = await api.runtime.sendNativeMessage(HOST, { type: "add", links: [link] });
  if (!reply?.ok) throw new Error(reply?.error ?? "no answer");
}

async function badge(good) {
  await api.action.setBadgeBackgroundColor({ color: good ? "#2e7d32" : "#b3261e" });
  await api.action.setBadgeText({ text: good ? "+" : "!" });
  setTimeout(() => api.action.setBadgeText({ text: "" }), 2500);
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

api.runtime.onMessage.addListener((msg, sender, reply) => {
  if (sender.id !== api.runtime.id || msg?.type !== "page") return false;
  send(msg.url, msg.kind).then(() => reply({ ok: true }), (e) => reply({ ok: false, error: String(e) }));
  return true;
});
