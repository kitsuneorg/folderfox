// A small button over a video. Put into pages only when the option is on.

(() => {
  const api = globalThis.browser ?? chrome;
  if (globalThis.folderfoxButton) return;
  globalThis.folderfoxButton = true;

  const text = (id) => api.i18n.getMessage(id);
  // What the menu offers; "" is what the plugin's settings say.
  const QUALITIES = ["", "2160", "1440", "1080", "720", "480", "360", "audio"];
  const nameOf = (q) => (q === "" ? text("qualityBest") : q === "audio" ? text("qualityAudio") : `${q}p`);
  // The part of an address that names one video.
  const VIDEO_PATH = /^(.*?\/(?:status|post|posts|video|videos|reel|reels|shorts|clip|clips|embed|v)\/[^/]+)/i;

  const host = document.createElement("div");
  // Closed, so that the page can neither restyle nor press it.
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `<style>
    :host { all: initial; position: fixed; z-index: 2147483647; display: none; font: 500 12px/1.3 system-ui, sans-serif; }
    .bar { display: flex; width: max-content; border: 1px solid rgb(255 255 255 / .25); border-radius: 999px;
      background: rgb(20 20 24 / .6); color: #fff; overflow: hidden; opacity: .75; transition: opacity .15s; }
    .bar:hover, .bar.open { opacity: 1; background: rgb(20 20 24 / .9); }
    button { display: flex; align-items: center; gap: 6px; padding: 5px; border: 0; background: none; color: inherit;
      font: inherit; cursor: pointer; white-space: nowrap; }
    button:hover { background: rgb(255 255 255 / .14); }
    .label, .more { display: none; }
    .bar:hover .grab, .bar.open .grab { padding-right: 8px; }
    .bar:hover .label, .bar.open .label { display: inline; }
    .bar:hover .more, .bar.open .more { display: flex; padding: 5px 8px; border-left: 1px solid rgb(255 255 255 / .2); }
    svg { width: 15px; height: 15px; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
    .menu { display: none; width: max-content; margin-top: 4px; padding: 4px; border-radius: 8px; background: rgb(20 20 24 / .94); color: #fff; }
    .menu.open { display: grid; }
    .menu button { padding: 5px 10px; border-radius: 6px; }
    .menu button[aria-checked=true]::after { content: "✓"; margin-left: auto; padding-left: 14px; }
  </style><div class="bar"><button type="button" class="grab"><svg viewBox="0 0 24 24"><path d="M12 4v11m-5-5 5 5 5-5M5 20h14"/></svg><span class="label"></span></button><button type="button" class="more" aria-haspopup="menu">▾</button></div><div class="menu" role="menu"></div>`;
  const bar = root.querySelector(".bar");
  const label = root.querySelector(".label");
  const menu = root.querySelector(".menu");

  let video = null;
  let hideAt = 0;
  let busy = false;
  let looked = 0;
  let quality = "";
  let side = "center";

  const showLabel = () => {
    label.textContent = quality ? `${text("buttonGrab")} · ${nameOf(quality)}` : text("buttonGrab");
  };
  const load = () =>
    api.storage.local.get({ quality: "", buttonPlace: "center" }).then((s) => {
      quality = QUALITIES.includes(s.quality) ? s.quality : "";
      side = ["left", "center", "right"].includes(s.buttonPlace) ? s.buttonPlace : "center";
      if (!busy) showLabel();
    });
  load();
  api.storage.onChanged.addListener(load);

  for (const q of QUALITIES) {
    const item = document.createElement("button");
    item.type = "button";
    item.setAttribute("role", "menuitemradio");
    item.textContent = nameOf(q);
    item.addEventListener("click", (e) => {
      quality = q;
      api.storage.local.set({ quality: q });
      send(e);
    });
    menu.append(item);
  }

  const isOpen = () => menu.classList.contains("open");

  function hide() {
    host.style.display = "none";
    menu.classList.remove("open");
    bar.classList.remove("open");
    video = null;
  }

  // Players keep their buttons at the bottom and in the top corners: the
  // middle of the top edge is mostly free, and the button is small there.
  function place(v) {
    const r = v.getBoundingClientRect();
    video = v;
    if (!host.isConnected) document.documentElement.append(host);
    host.style.display = "block";
    const [left, right] = [Math.max(r.left, 0), Math.min(r.right, innerWidth)];
    const at = { left: [left + 10, "none"], right: [right - 10, "translateX(-100%)"], center: [(left + right) / 2, "translateX(-50%)"] }[side];
    host.style.left = `${at[0]}px`;
    host.style.transform = at[1];
    host.style.top = `${Math.max(r.top, 0) + 8}px`;
    hideAt = Date.now() + 2500;
    setTimeout(() => { if (!busy && !isOpen() && Date.now() >= hideAt) hide(); }, 2600);
  }

  function under(x, y, path) {
    const found = path.find((n) => n instanceof HTMLVideoElement);
    const all = found ? [found] : [...document.querySelectorAll("video")];
    return all.find((v) => {
      const r = v.getBoundingClientRect();
      return r.width >= 200 && r.height >= 110 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    });
  }

  /** One video's address, or "" when the link leads elsewhere. */
  function videoKey(href) {
    try {
      const u = new URL(href, location.href);
      if (!/^https?:$/.test(u.protocol)) return "";
      const id = u.searchParams.get("v");
      if (id && /\/watch$/.test(u.pathname)) return `${u.origin}/watch?v=${id}`;
      if (u.hostname === "youtu.be") return `https://www.youtube.com/watch?v=${u.pathname.slice(1)}`;
      const path = VIDEO_PATH.exec(u.pathname)?.[1];
      return path ? u.origin + path : "";
    } catch {
      return "";
    }
  }

  /**
   * The address of this very video when it plays in a feed: the one video
   * link of its card. Given the page itself, the plugin would take all of it.
   */
  function ownLink(v) {
    const here = videoKey(location.href);
    if (here) return "";
    for (let n = v, i = 0; n && i < 12; n = n.parentElement, i++) {
      if (n instanceof HTMLAnchorElement && videoKey(n.href)) return videoKey(n.href);
      const found = new Set([...n.querySelectorAll("a[href]")].map((a) => videoKey(a.href)).filter(Boolean));
      // More than one: this is the feed, not the card.
      if (found.size > 1) return "";
      if (found.size === 1) return [...found][0];
    }
    return "";
  }

  addEventListener("pointermove", (e) => {
    const now = Date.now();
    if (busy || isOpen() || document.fullscreenElement || now - looked < 120) return;
    looked = now;
    if (e.composedPath()[0] === host) {
      hideAt = now + 2500;
      return;
    }
    const v = under(e.clientX, e.clientY, e.composedPath());
    if (v) place(v);
    else if (video) hide();
  }, { capture: true, passive: true });
  addEventListener("pointerdown", (e) => { if (isOpen() && e.composedPath()[0] !== host) hide(); }, true);
  addEventListener("scroll", () => { if (!busy) hide(); }, { capture: true, passive: true });
  addEventListener("fullscreenchange", hide, true);

  root.querySelector(".more").addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    for (const [i, item] of [...menu.children].entries()) item.setAttribute("aria-checked", String(QUALITIES[i] === quality));
    menu.classList.toggle("open");
    bar.classList.toggle("open", isOpen());
    hideAt = Date.now() + 2500;
  });

  async function send(e) {
    e.preventDefault();
    e.stopPropagation();
    if (!e.isTrusted || busy || !video) return;
    // A page may hide the button to catch a click.
    if (host.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) === false) return;
    busy = true;
    menu.classList.remove("open");
    bar.classList.add("open");
    label.textContent = "…";
    let ok = false;
    try {
      const msg = { type: "grab", src: video.currentSrc || "", link: ownLink(video), quality };
      ok = (await api.runtime.sendMessage(msg))?.ok;
    } catch {
      // The extension was updated or switched off; the page needs a reload.
    }
    label.textContent = text(ok ? "buttonSent" : "buttonFailed");
    setTimeout(() => { busy = false; hide(); showLabel(); }, 1800);
  }
  root.querySelector(".grab").addEventListener("click", send);
})();
