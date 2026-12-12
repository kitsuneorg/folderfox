const api = globalThis.browser ?? chrome;
const text = (id) => api.i18n.getMessage(id);
const $ = (id) => document.getElementById(id);

for (const el of document.querySelectorAll("[data-text]")) el.textContent = text(el.dataset.text);
document.documentElement.lang = api.i18n.getUILanguage();

// The plugin has put out a newer extension: the browser loads it on a reload.
api.storage.local.get({ newer: "" }).then(({ newer }) => {
  if (!newer || newer === api.runtime.getManifest().version) return;
  $("newerText").textContent = api.i18n.getMessage("newer", [newer]);
  $("newer").hidden = false;
});
$("reload").addEventListener("click", () => {
  const firefox = typeof browser !== "undefined" && api.runtime.getURL("").startsWith("moz-extension:");
  api.tabs.create({ url: firefox ? "about:debugging#/runtime/this-firefox" : `chrome://extensions/?id=${api.runtime.id}` });
});

for (const button of document.querySelectorAll("[data-kind]")) {
  button.addEventListener("click", async () => {
    const [tab] = await api.tabs.query({ active: true, currentWindow: true });
    if (!/^https?:/i.test(tab?.url ?? "")) {
      $("status").textContent = text("noPage");
      return;
    }
    const reply = await api.runtime.sendMessage({ type: "page", url: tab.url, kind: button.dataset.kind });
    $("status").textContent = text(reply?.ok ? "sent" : "noHost");
  });
}

// What each option needs from the browser, asked for when it is switched on.
const NEEDS = {
  intercept: { permissions: ["downloads"] },
  cookies: { permissions: ["cookies"], origins: ["<all_urls>"] },
  media: { permissions: ["webRequest"], origins: ["<all_urls>"] },
  button: { permissions: ["webRequest"], origins: ["<all_urls>"] },
};

/** Gives back what no other option needs. */
async function giveBack(id) {
  const saved = await api.storage.local.get(Object.fromEntries(Object.keys(NEEDS).map((k) => [k, false])));
  const others = Object.keys(NEEDS).filter((k) => k !== id && saved[k]).map((k) => NEEDS[k]);
  const left = (what) => (NEEDS[id][what] ?? []).filter((p) => !others.some((o) => o[what]?.includes(p)));
  const [permissions, origins] = [left("permissions"), left("origins")];
  if (permissions.length || origins.length) await api.permissions.remove({ permissions, origins }).catch(() => {});
}

api.storage.local.get({ intercept: false, cookies: false, media: false, button: false, megabytes: 1 }).then((saved) => {
  $("megabytes").value = saved.megabytes;
  for (const id of Object.keys(NEEDS)) {
    api.permissions.contains(NEEDS[id]).then((has) => { $(id).checked = saved[id] && has; });
    $(id).addEventListener("change", async () => {
      const on = $(id).checked;
      // Saved first: the question of the browser may close this popup.
      api.storage.local.set({ [id]: on });
      if (on && !(await api.permissions.request(NEEDS[id]).catch(() => false))) {
        $(id).checked = false;
        api.storage.local.set({ [id]: false });
      }
      if (!on) giveBack(id);
      if (id === "media") showFiles(on && $(id).checked);
    });
  }
  if (saved.media) api.permissions.contains(NEEDS.media).then(showFiles);
});

api.storage.local.get({ buttonPlace: "center" }).then(({ buttonPlace }) => { $("buttonPlace").value = buttonPlace; });
$("buttonPlace").addEventListener("change", () => api.storage.local.set({ buttonPlace: $("buttonPlace").value }));

$("megabytes").addEventListener("change", () => {
  const value = Math.min(Math.max(Number($("megabytes").value) || 0, 0), 100000);
  $("megabytes").value = value;
  api.storage.local.set({ megabytes: value });
});

// ---- Files of the page ----

function size(bytes) {
  const units = text("units").split(" ");
  let u = 0;
  for (; bytes >= 1024 && u < 3; u++) bytes /= 1024;
  return `${bytes >= 100 || !u ? Math.round(bytes) : bytes.toFixed(1)} ${units[u]}`;
}

function time(seconds) {
  const two = (n) => String(Math.floor(n)).padStart(2, "0");
  const [h, m, s] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
  return h ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/** Runs in the page: its links. */
function linksOfPage() {
  return [...document.querySelectorAll("a[href]")].slice(0, 5000).map((a) => ({ url: a.href, saves: a.hasAttribute("download") }));
}

async function filesOfPage(tab) {
  try {
    const [{ result }] = await api.scripting.executeScript({ target: { tabId: tab.id }, func: linksOfPage });
    const files = result.filter((l) => (/^https?:/i.test(l.url) && (l.saves || FILE_EXT.test(pathOf(l.url)))) || /^magnet:\?/i.test(l.url));
    return [...new Set(files.map((l) => l.url))].slice(0, 300).map((url) => ({ url, kind: "file" }));
  } catch {
    return []; // A page of the browser itself.
  }
}

function nameOf(item, tab) {
  if (item.kind === "stream") return tab.title || item.url;
  if (/^magnet:/i.test(item.url)) return new URLSearchParams(item.url.slice(8)).get("dn") || "magnet";
  const last = pathOf(item.url).split("/").pop();
  try {
    return decodeURIComponent(last) || item.url;
  } catch {
    return last;
  }
}

async function showFiles(on) {
  $("files").hidden = !on;
  if (!on) return;
  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  if (!tab) return;
  const [reply, files] = await Promise.all([api.runtime.sendMessage({ type: "media", tab: tab.id }), filesOfPage(tab)]);
  const rows = [...(reply?.list ?? []), ...files].map((item) => {
    const row = document.createElement("label");
    const box = Object.assign(document.createElement("input"), { type: "checkbox" });
    const about = document.createElement("span");
    const name = Object.assign(document.createElement("span"), { className: "name", textContent: nameOf(item, tab) });
    const facts = [
      item.kind === "file" ? "" : text(item.kind === "audio" ? "audio" : "video"),
      item.live ? text("live") : "",
      item.seconds && !item.live ? time(item.seconds) : "",
      item.size ? size(item.size) : "",
      /^https?:/i.test(item.url) ? new URL(item.url).host : "",
    ];
    about.append(name, Object.assign(document.createElement("span"), { className: "about", textContent: facts.filter(Boolean).join(" · ") }));
    row.title = item.url;
    row.append(box, about);
    let height = null;
    if (item.kind === "stream") {
      height = document.createElement("select");
      height.append(new Option(text("best"), ""), ...(item.heights ?? []).map((h) => new Option(`${h}p`, h)), new Option(text("audio"), "audio"));
      row.append(height);
    }
    const li = document.createElement("li");
    li.append(row);
    return { li, box, height, item };
  });
  $("found").replaceChildren(...rows.map((r) => r.li));
  $("nothing").hidden = rows.length > 0;
  const chosen = () => rows.filter((r) => r.box.checked);
  const count = () => {
    $("take").hidden = !rows.length;
    $("take").disabled = !chosen().length;
    $("take").textContent = `${text("take")} (${chosen().length})`;
  };
  rows.forEach((r) => r.box.addEventListener("change", count));
  count();
  $("take").onclick = async () => {
    const title = (tab.title ?? "").replace(/\s+/g, " ").trim().slice(0, 150);
    const links = chosen().map(({ item, height }) => {
      const link = { url: item.url, kind: "file", referer: tab.url };
      return item.kind === "stream" ? { ...link, kind: "video", stream: item.url, name: title, quality: height.value } : link;
    });
    const sent = await api.runtime.sendMessage({ type: "links", links });
    $("status").textContent = text(sent?.ok ? "sent" : "noHost");
  };
}
