// Talks to the Colomboracle desktop app on 127.0.0.1. The app checks the pairing
// token and that requests come from this extension's ID.
const DEFAULTS = { port: 47800, token: "" };

async function cfg() {
  return chrome.storage.local.get(DEFAULTS);
}

async function api(path, init = {}) {
  const { port, token } = await cfg();
  const ctl = new AbortController();
  const t = setTimeout(() => ctl.abort(), 8000);
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, {
      ...init,
      signal: ctl.signal,
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${token}`,
        "X-Colomboracle-Ext": chrome.runtime.getManifest().version,
        ...(init.headers || {}),
      },
    });
    if (res.status === 401 || res.status === 403) {
      return { ok: false, error: "El código de emparejamiento no coincide. Cópialo de la app (Ajustes) a las opciones de la extensión." };
    }
    if (!res.ok) return { ok: false, error: `La app respondió ${res.status}` };
    if (res.status === 204) return { ok: true, body: null };
    return { ok: true, body: await res.json() };
  } catch (_) {
    return { ok: false, error: "No encuentro la app Colomboracle. ¿Está abierta?" };
  } finally {
    clearTimeout(t);
  }
}

chrome.runtime.onMessage.addListener((msg, _sender, reply) => {
  (async () => {
    switch (msg && msg.type) {
      case "health":
        return api("/health");
      case "dub": {
        const r = await api("/jobs", { method: "POST", body: JSON.stringify(msg.media) });
        return r.ok ? { ok: true, job: r.body } : r;
      }
      case "job": {
        const r = await api(`/jobs/${encodeURIComponent(msg.id)}`);
        return r.ok ? { ok: true, job: withTrackUrl(r.body, await cfg()) } : r;
      }
      case "event":
        return api("/events", { method: "POST", body: JSON.stringify(msg.event) });
      case "seen":
        return api("/videos", { method: "POST", body: JSON.stringify(msg.media) });
      case "audio":
        // The page can't send the pairing code, so the audio travels through here.
        return fetchAudio(msg.path);
      case "job-for": {
        const r = await api(`/jobs?mediaId=${encodeURIComponent(msg.mediaId)}`);
        return r.ok ? { ok: true, job: r.body && withTrackUrl(r.body, await cfg()) } : r;
      }
      default:
        return { ok: false, error: "mensaje desconocido" };
    }
  })().then(reply);
  return true; // async reply
});

function withTrackUrl(job, { port }) {
  if (job && job.track && !job.trackUrl) job.trackUrl = `http://127.0.0.1:${port}${job.track}`;
  return job;
}

async function fetchAudio(path) {
  const { port, token } = await cfg();
  try {
    const res = await fetch(`http://127.0.0.1:${port}${path}`, {
      headers: { Authorization: `Bearer ${token}`, "X-Colomboracle-Ext": chrome.runtime.getManifest().version },
    });
    if (!res.ok) return { ok: false, error: `La app respondió ${res.status}` };
    const buf = new Uint8Array(await res.arrayBuffer());
    let bin = "";
    for (let i = 0; i < buf.length; i += 0x8000) bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
    return { ok: true, type: res.headers.get("Content-Type") || "audio/mpeg", b64: btoa(bin) };
  } catch (_) {
    return { ok: false, error: "No encuentro la app Colomboracle. ¿Está abierta?" };
  }
}
