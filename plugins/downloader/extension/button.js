// A small button over a video. Put into pages only when the option is on.

(() => {
  const api = globalThis.browser ?? chrome;
  if (globalThis.folderfoxButton) return;
  globalThis.folderfoxButton = true;

  const text = (id) => api.i18n.getMessage(id);
  const host = document.createElement("div");
  // Closed, so that the page can neither restyle nor press it.
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `<style>
    :host { all: initial; position: fixed; z-index: 2147483647; display: none; }
    button { display: flex; align-items: center; gap: 6px; padding: 5px 10px 5px 8px; border: 1px solid rgb(255 255 255 / .25);
      border-radius: 8px; background: rgb(20 20 24 / .82); color: #fff; font: 500 12px/1.3 system-ui, sans-serif; cursor: pointer; }
    button:hover { background: rgb(50 50 60 / .92); }
    svg { width: 14px; height: 14px; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
  </style><button type="button"><svg viewBox="0 0 24 24"><path d="M12 4v11m-5-5 5 5 5-5M5 20h14"/></svg><span></span></button>`;
  const button = root.querySelector("button");
  const label = root.querySelector("span");

  let video = null;
  let hideAt = 0;
  let busy = false;
  let looked = 0;

  function hide() {
    host.style.display = "none";
    video = null;
  }

  function place(v) {
    const r = v.getBoundingClientRect();
    if (v !== video) {
      label.textContent = text("buttonGrab");
      video = v;
    }
    if (!host.isConnected) document.documentElement.append(host);
    host.style.display = "block";
    const width = host.offsetWidth || 110;
    host.style.left = `${Math.max(Math.min(r.right, innerWidth) - width - 10, 4)}px`;
    host.style.top = `${Math.max(r.top, 0) + 10}px`;
    hideAt = Date.now() + 2500;
    setTimeout(() => { if (!busy && Date.now() >= hideAt) hide(); }, 2600);
  }

  function under(x, y, path) {
    const found = path.find((n) => n instanceof HTMLVideoElement);
    const all = found ? [found] : [...document.querySelectorAll("video")];
    return all.find((v) => {
      const r = v.getBoundingClientRect();
      return r.width >= 200 && r.height >= 110 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    });
  }

  addEventListener("pointermove", (e) => {
    const now = Date.now();
    if (busy || document.fullscreenElement || now - looked < 120) return;
    looked = now;
    if (e.composedPath()[0] === host) {
      hideAt = now + 2500;
      return;
    }
    const v = under(e.clientX, e.clientY, e.composedPath());
    if (v) place(v);
    else if (video) hide();
  }, { capture: true, passive: true });
  addEventListener("scroll", () => { if (!busy) hide(); }, { capture: true, passive: true });
  addEventListener("fullscreenchange", hide, true);

  button.addEventListener("click", async (e) => {
    e.preventDefault();
    e.stopPropagation();
    if (!e.isTrusted || busy || !video) return;
    // A page may hide the button to catch a click.
    if (host.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) === false) return;
    busy = true;
    label.textContent = "…";
    let ok = false;
    try {
      ok = (await api.runtime.sendMessage({ type: "grab", src: video.currentSrc || "" }))?.ok;
    } catch {
      // The extension was updated or switched off; the page needs a reload.
    }
    label.textContent = text(ok ? "buttonSent" : "buttonFailed");
    setTimeout(() => { busy = false; hide(); }, 1800);
  });
})();
