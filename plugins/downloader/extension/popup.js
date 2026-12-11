const api = globalThis.browser ?? chrome;
const text = (id) => api.i18n.getMessage(id);
const $ = (id) => document.getElementById(id);

for (const el of document.querySelectorAll("[data-text]")) el.textContent = text(el.dataset.text);
document.documentElement.lang = api.i18n.getUILanguage();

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
};

api.storage.local.get({ intercept: false, cookies: false, megabytes: 1 }).then((saved) => {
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
      if (!on) api.permissions.remove(NEEDS[id]).catch(() => {});
    });
  }
});

$("megabytes").addEventListener("change", () => {
  const value = Math.min(Math.max(Number($("megabytes").value) || 0, 0), 100000);
  $("megabytes").value = value;
  api.storage.local.set({ megabytes: value });
});
