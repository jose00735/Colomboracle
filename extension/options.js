const $ = (id) => document.getElementById(id);
const DEFAULTS = { port: 47800, token: "", duck: 0.1, autoDub: false };

async function load() {
  const s = await chrome.storage.local.get(DEFAULTS);
  $("port").value = s.port;
  $("token").value = s.token;
  $("duck").value = Math.round(s.duck * 100);
  $("duckv").textContent = `${Math.round(s.duck * 100)}%`;
  $("autoDub").checked = s.autoDub;
  $("extid").textContent = chrome.runtime.id;
}

function save() {
  const port = Math.min(65535, Math.max(1024, parseInt($("port").value, 10) || 47800));
  const duck = (parseInt($("duck").value, 10) || 0) / 100;
  $("duckv").textContent = `${Math.round(duck * 100)}%`;
  chrome.storage.local.set({ port, token: $("token").value.trim(), duck, autoDub: $("autoDub").checked });
}

["port", "token", "duck", "autoDub"].forEach((id) => $(id).addEventListener("input", save));
$("test").addEventListener("click", async () => {
  save();
  $("status").textContent = "Probando…";
  $("status").className = "";
  const r = await chrome.runtime.sendMessage({ type: "health" });
  $("status").textContent = r.ok ? `Conectado a Colomboracle ${r.body.version || ""}` : r.error;
  $("status").className = r.ok ? "ok" : "warn";
});
load();
