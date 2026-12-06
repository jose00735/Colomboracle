const $ = (id) => document.getElementById(id);
const DEFAULTS = { port: 47800, token: "", duck: 0.1, autoDub: false, testSample: false, lookahead: "next", lookaheadN: 3 };

async function load() {
  const s = await chrome.storage.local.get(DEFAULTS);
  $("port").value = s.port;
  $("token").value = s.token;
  $("duck").value = Math.round(s.duck * 100);
  $("duckv").textContent = `${Math.round(s.duck * 100)}%`;
  $("autoDub").checked = s.autoDub;
  $("testSample").checked = s.testSample;
  $("lookahead").value = s.lookahead;
  $("lookaheadN").value = s.lookaheadN;
  $("nWrap").hidden = s.lookahead !== "next";
  $("extid").textContent = chrome.runtime.id;
}

function save() {
  const port = Math.min(65535, Math.max(1024, parseInt($("port").value, 10) || 47800));
  const duck = (parseInt($("duck").value, 10) || 0) / 100;
  $("duckv").textContent = `${Math.round(duck * 100)}%`;
  chrome.storage.local.set({ port, token: $("token").value.trim(), duck, autoDub: $("autoDub").checked, testSample: $("testSample").checked,
    lookahead: $("lookahead").value, lookaheadN: Math.min(20, Math.max(1, parseInt($("lookaheadN").value, 10) || 3)) });
  $("nWrap").hidden = $("lookahead").value !== "next";
}

["port", "token", "duck", "autoDub", "testSample", "lookahead", "lookaheadN"].forEach((id) => { $(id).addEventListener("input", save); $(id).addEventListener("change", save); });
$("test").addEventListener("click", async () => {
  save();
  $("status").textContent = "Probando…";
  $("status").className = "";
  const r = await chrome.runtime.sendMessage({ type: "health" });
  $("status").textContent = r.ok ? `Conectado a Colomboracle ${r.body.version || ""}` : r.error;
  $("status").className = r.ok ? "ok" : "warn";
});

// ---------- talking to the app directly (this page is the extension's own origin) ----------
async function call(path, init = {}) {
  const { port, token } = await chrome.storage.local.get(DEFAULTS);
  const res = await fetch(`http://127.0.0.1:${port}${path}`, {
    ...init,
    headers: { Authorization: `Bearer ${token}`, "X-Colomboracle-Ext": chrome.runtime.getManifest().version, ...(init.headers || {}) },
  });
  if (res.status === 401 || res.status === 403) throw new Error("El código de emparejamiento no coincide.");
  if (!res.ok) throw new Error((await res.text()) || `La app respondió ${res.status}`);
  return res;
}
const fail = (e) => (e instanceof TypeError ? "No encuentro la app Colomboracle. ¿Está abierta?" : e.message);
function setStatus(id, text, cls = "") {
  $(id).textContent = text;
  $(id).className = cls;
}

// ---------- test sample ----------
let sampleAudio = null;
$("sampleListen").addEventListener("click", async () => {
  if (sampleAudio) {
    sampleAudio.pause();
    URL.revokeObjectURL(sampleAudio.src);
    sampleAudio = null;
    $("sampleListen").textContent = "Escuchar aquí";
    return setStatus("sampleStatus", "");
  }
  try {
    const blob = await (await call("/sample.wav")).blob();
    sampleAudio = new Audio(URL.createObjectURL(blob));
    sampleAudio.onended = () => $("sampleListen").click();
    await sampleAudio.play();
    $("sampleListen").textContent = "Detener";
    setStatus("sampleStatus", "Sonando (20 s)");
  } catch (e) {
    setStatus("sampleStatus", fail(e), "warn");
  }
});

// ---------- assign an MP3 ----------
async function loadVideos() {
  const sel = $("video");
  const keep = sel.value;
  sel.innerHTML = "";
  try {
    const videos = await (await call("/videos")).json();
    if (!videos.length) {
      sel.add(new Option("Abre un video en MyLearn para que aparezca aquí", ""));
      sel.disabled = true;
      return;
    }
    sel.disabled = false;
    for (const v of videos) {
      const mark = v.hasAudio ? ` ✓ (${v.audioSource})` : "";
      sel.add(new Option(v.name + mark, v.mediaId));
    }
    if ([...sel.options].some((o) => o.value === keep)) sel.value = keep;
  } catch (e) {
    sel.add(new Option(fail(e), ""));
    sel.disabled = true;
  }
}
$("reloadVideos").addEventListener("click", loadVideos);
$("assign").addEventListener("click", async () => {
  const id = $("video").value;
  const file = $("mp3").files[0];
  if (!id) return setStatus("assignStatus", "Elige un video.", "warn");
  if (!file) return setStatus("assignStatus", "Elige un archivo MP3.", "warn");
  $("assign").disabled = true;
  setStatus("assignStatus", "Enviando…");
  try {
    const entry = await (
      await call(`/library/${encodeURIComponent(id)}/audio`, { method: "PUT", headers: { "Content-Type": "audio/mpeg" }, body: file })
    ).json();
    setStatus("assignStatus", `Guardado como ${entry.file.split("/").pop()}`, "ok");
    $("mp3").value = "";
    loadVideos();
  } catch (e) {
    setStatus("assignStatus", fail(e), "warn");
  } finally {
    $("assign").disabled = false;
  }
});

load();
loadVideos();
