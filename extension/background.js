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
      case "subtitles": {
        // The Spanish script (from MyLearn or translated), as WebVTT text.
        const r = await api(`/subtitles/${encodeURIComponent(msg.mediaId)}`);
        return r.ok ? { ok: true, cues: (r.body && r.body.cues) || [] } : r;
      }
      case "audio":
        // The page can't send the pairing code, so the audio travels through here.
        return fetchAudio(msg.path);
      case "role":
        return { collector: !!(_sender.tab && (await collectorTabId()) === _sender.tab.id) };
      case "lessons":
        if (_sender.tab) await rememberLessons(_sender.tab.id, msg.info);
        return planAhead(msg.info, null);
      case "collected":
        return onCollected(_sender.tab && _sender.tab.id, msg.media);
      case "plan-now": {
        // popup buttons: prepare this module / the whole course, for the given tab
        const info = await lessonsFor(msg.tabId);
        if (!info) return { ok: false, error: "Abre una lección de MyLearn en esta pestaña." };
        return planAhead(info, msg.mode);
      }
      case "ahead-status":
        return { ok: true, ...(await aheadStatus()) };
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

// ---------- look-ahead ----------
// Prepares upcoming lessons before you get to them. MyLearn only reveals a lesson's video
// (and its caption link) when the lesson is opened, so we open them one at a time in a
// minimized window, paused and muted, read the video details, and send them to the app,
// which saves the captions right away and queues the rest.
const AHEAD_DEFAULTS = { lookahead: "next", lookaheadN: 3 };
const LOAD_TIMEOUT_MS = 30000;
let running = false;
let waiter = null; // { componentId, resolve }

const session = chrome.storage.session;

async function collectorTabId() {
  return (await session.get({ collectorTab: null })).collectorTab;
}

async function rememberLessons(tabId, info) {
  await session.set({ ["lessons:" + tabId]: info });
}
async function lessonsFor(tabId) {
  return (await session.get({ ["lessons:" + tabId]: null }))["lessons:" + tabId];
}

async function aheadStatus() {
  const { aheadQueue = [], aheadDone = 0 } = await session.get(["aheadQueue", "aheadDone"]);
  return { pending: aheadQueue.length, done: aheadDone, running };
}

function pickTargets(info, mode, n) {
  const all = info.lessons || [];
  const at = all.findIndex((l) => l.componentId === info.current);
  if (mode === "course") return all.filter((l) => l.componentId !== info.current);
  if (at < 0) return [];
  if (mode === "module") {
    const mod = all[at].module;
    return all.filter((l, i) => i !== at && l.module === mod);
  }
  return all.slice(at + 1, at + 1 + Math.max(0, n));
}

// mode: null = use the setting (automatic, on every lesson you open)
async function planAhead(info, mode) {
  const { lookahead, lookaheadN } = await chrome.storage.local.get(AHEAD_DEFAULTS);
  const m = mode || lookahead;
  if (!info || m === "off") return { ok: true, queued: 0 };
  const course = info.course || "";
  let targets = pickTargets(info, m, lookaheadN).map((l) => ({ ...l, course }));
  if (!targets.length) return { ok: true, queued: 0 };

  // Skip lessons the app already has (audio, or a dub queued/in progress), and ones that
  // turned out not to be videos (Skill Checks, readings) in this browser session.
  const known = new Set();
  const r = await api("/videos");
  if (!r.ok) return r;
  for (const v of r.body || []) {
    if (v.hasAudio || v.hasJob) known.add(String(v.pageUrl || "").split("?")[0].split("/").pop());
  }
  const { aheadQueue = [], aheadSkip = [] } = await session.get(["aheadQueue", "aheadSkip"]);
  const queued = new Set(aheadQueue.map((l) => l.componentId));
  targets = targets.filter((l) => !known.has(l.componentId) && !aheadSkip.includes(l.componentId) && !queued.has(l.componentId));
  if (!targets.length) return { ok: true, queued: 0 };
  await session.set({ aheadQueue: aheadQueue.concat(targets) });
  runCollector();
  return { ok: true, queued: targets.length };
}

async function runCollector() {
  if (running) return;
  running = true;
  // MV3 workers sleep after ~30 s without events; keep this one awake while we work.
  const keepAlive = setInterval(() => chrome.runtime.getPlatformInfo(), 20000);
  let win = null;
  try {
    for (;;) {
      const { aheadQueue = [] } = await session.get("aheadQueue");
      const next = aheadQueue[0];
      if (!next) break;
      let tabId = await collectorTabId();
      try {
        if (tabId == null) {
          win = await chrome.windows.create({ url: next.url, state: "minimized", focused: false });
          tabId = win.tabs[0].id;
          await session.set({ collectorTab: tabId, collectorWindow: win.id });
        } else {
          await chrome.tabs.update(tabId, { url: next.url });
        }
      } catch (_) {
        // the window was closed by hand: start a new one
        await session.set({ collectorTab: null, collectorWindow: null });
        continue;
      }
      const media = await new Promise((resolve) => {
        waiter = { componentId: next.componentId, resolve };
        setTimeout(() => resolve(null), LOAD_TIMEOUT_MS);
      });
      waiter = null;
      const { aheadQueue: q2 = [], aheadSkip = [], aheadDone = 0 } = await session.get(["aheadQueue", "aheadSkip", "aheadDone"]);
      const rest = q2.filter((l) => l.componentId !== next.componentId);
      if (media) {
        await api("/jobs", { method: "POST", body: JSON.stringify({ ...media, prefetch: true }) });
        await session.set({ aheadQueue: rest, aheadDone: aheadDone + 1 });
      } else {
        // no video showed up: probably a Skill Check or reading; don't try again this session
        await session.set({ aheadQueue: rest, aheadSkip: aheadSkip.concat(next.componentId) });
      }
    }
  } finally {
    clearInterval(keepAlive);
    const { collectorWindow } = await session.get({ collectorWindow: null });
    if (collectorWindow != null) chrome.windows.remove(collectorWindow).catch(() => {});
    await session.set({ collectorTab: null, collectorWindow: null });
    running = false;
  }
}

async function onCollected(tabId, media) {
  if (tabId == null || tabId !== (await collectorTabId()) || !waiter || !media) return { ok: true };
  const page = String(media.pageUrl || "").split("?")[0].split("/").pop();
  if (page !== waiter.componentId) return { ok: true }; // a stale report from the previous lesson
  waiter.resolve(media);
  return { ok: true };
}

// If the worker restarted mid-run, pick the queue up again.
session.get("aheadQueue").then(({ aheadQueue = [] }) => aheadQueue.length && runCollector());
