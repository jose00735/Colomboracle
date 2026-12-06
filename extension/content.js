// Isolated-world content script: injects the "Doblar al español" button into the
// Brightcove control bar, asks the companion app for a dub, and plays the Spanish
// track in sync with the video while ducking the original audio.
(() => {
  const BRIDGE = "colomboracle-bridge";
  let media = null; // latest info from page-bridge.js
  let job = null; // { id, state, progress, trackUrl, error }
  let pollTimer = null;
  let dub = null; // { audio, video, timers, prevVolume }
  let settings = { duck: 0.1, autoDub: false };

  chrome.storage.local.get({ duck: 0.1, autoDub: false }).then((s) => (settings = s));
  chrome.storage.onChanged.addListener((ch) => {
    for (const [k, v] of Object.entries(ch)) settings[k] = v.newValue;
    if (dub && ch.duck) dub.video.volume = dub.prevVolume * settings.duck;
  });

  // ---------- bridge ----------
  window.addEventListener("message", (e) => {
    if (e.source !== window || !e.data || e.data.source !== BRIDGE) return;
    if (e.data.type === "media") {
      if (!media || media.mediaId !== e.data.info.mediaId) {
        stopDub();
        job = null;
        clearInterval(pollTimer);
      }
      media = e.data.info;
      ensureButton();
      refreshStatus();
      if (settings.autoDub && !job) startDub();
    } else if (e.data.type === "gone") {
      stopDub();
    }
  });
  window.postMessage({ source: "colomboracle-content", type: "hello" }, location.origin);

  // ---------- button ----------
  function video() {
    return document.querySelector("video.vjs-tech");
  }

  function ensureButton() {
    const bar = document.querySelector(".video-js .vjs-control-bar");
    if (!bar || bar.querySelector(".colombo-dub-btn")) return;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "vjs-control vjs-button colombo-dub-btn";
    btn.innerHTML = '<span class="colombo-pill">ES</span>';
    btn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      onClick();
    });
    const anchor = bar.querySelector(".vjs-subs-caps-button") || bar.querySelector(".vjs-fullscreen-control");
    bar.insertBefore(btn, anchor);
    render();
  }

  new MutationObserver(() => media && ensureButton()).observe(document.documentElement, { childList: true, subtree: true });

  function render() {
    const btn = document.querySelector(".colombo-dub-btn");
    if (!btn) return;
    const pill = btn.querySelector(".colombo-pill");
    let state = "idle", text = "Doblar al español", title = "Doblar este video al español (Alt+E)";
    if (dub) {
      state = "playing-es"; text = "ES ✓"; title = "Escuchando en español. Clic para volver al inglés (Alt+E)";
    } else if (job && job.state === "ready") {
      state = "ready"; text = "Escuchar en español"; title = "El doblaje está listo (Alt+E)";
    } else if (job && job.state === "error") {
      state = "error"; text = "Reintentar"; title = job.error || "Algo falló";
    } else if (job) {
      state = "working"; text = `Doblando… ${Math.round((job.progress || 0) * 100)}%`; title = job.stage || "Trabajando";
    }
    btn.dataset.state = state;
    pill.textContent = text;
    btn.title = title;
  }

  function onClick() {
    if (dub) return stopDub();
    if (job && job.state === "ready") return startPlayback();
    startDub();
  }

  document.addEventListener("keydown", (e) => {
    if (e.altKey && (e.key === "e" || e.key === "E") && media) {
      e.preventDefault();
      onClick();
    }
  });

  // ---------- companion ----------
  async function ask(msg) {
    try {
      return await chrome.runtime.sendMessage(msg);
    } catch (err) {
      return { ok: false, error: String(err) };
    }
  }

  async function refreshStatus() {
    if (!media) return;
    const r = await ask({ type: "job-for", mediaId: media.mediaId });
    if (r && r.ok && r.job) {
      job = r.job;
      if (job.state !== "ready" && job.state !== "error") poll();
    }
    render();
  }

  async function startDub() {
    if (!media) return;
    job = { state: "starting", progress: 0 };
    render();
    const r = await ask({ type: "dub", media });
    if (!r || !r.ok) {
      job = { state: "error", error: (r && r.error) || "No hubo respuesta" };
      return render();
    }
    job = r.job;
    render();
    poll();
  }

  function poll() {
    clearInterval(pollTimer);
    pollTimer = setInterval(async () => {
      if (!job || !job.id) return clearInterval(pollTimer);
      const r = await ask({ type: "job", id: job.id });
      if (!r || !r.ok) return; // transient; keep polling
      job = r.job;
      render();
      if (job.state === "ready" || job.state === "error") {
        clearInterval(pollTimer);
        if (job.state === "ready" && settings.autoDub) startPlayback();
      }
    }, 1000);
  }

  // ---------- reports to the app's activity log ----------
  let lastResync = 0;
  function report(state, extra = {}) {
    if (!media) return;
    ask({ type: "event", event: { state, mediaId: media.mediaId, ...extra } });
  }

  // ---------- synced playback ----------
  function startPlayback() {
    const v = video();
    if (!v || !job || !job.trackUrl) return;
    stopDub();
    const audio = new Audio(job.trackUrl);
    audio.preload = "auto";
    audio.playbackRate = v.playbackRate;
    const d = { audio, video: v, prevVolume: v.volume, timers: [], handlers: [] };
    v.volume = d.prevVolume * settings.duck;

    const on = (ev, fn) => {
      v.addEventListener(ev, fn);
      d.handlers.push([ev, fn]);
    };
    const seek = () => {
      try { audio.currentTime = v.currentTime; } catch (_) {}
    };
    on("play", () => { seek(); audio.play().catch(() => {}); });
    on("pause", () => audio.pause());
    on("waiting", () => audio.pause());
    on("playing", () => { seek(); audio.play().catch(() => {}); });
    on("seeking", seek);
    on("ratechange", () => (audio.playbackRate = v.playbackRate));
    on("volumechange", () => {
      // keep the user's own volume changes, applied to the dub
      if (Math.abs(v.volume - d.prevVolume * settings.duck) > 0.02) {
        d.prevVolume = Math.min(1, v.volume / Math.max(settings.duck, 0.01));
      }
      audio.volume = Math.min(1, d.prevVolume);
      audio.muted = v.muted;
    });
    // drift correction: nudge if > 80 ms apart; tell the app once we're in sync
    let reportedSync = false;
    d.timers.push(setInterval(() => {
      if (v.paused || audio.paused) return;
      const drift = Math.abs(audio.currentTime - v.currentTime) * 1000;
      if (drift > 80) {
        seek();
        if (reportedSync && Date.now() - lastResync > 5000) {
          lastResync = Date.now();
          report("resync", { driftMs: drift });
        }
      } else if (!reportedSync) {
        reportedSync = true;
        report("synced", { driftMs: drift });
      }
    }, 250));
    audio.addEventListener("error", () => report("error", { detail: "no se pudo cargar la pista en español" }));
    report("started");

    dub = d;
    seek();
    if (!v.paused) audio.play().catch(() => {});
    render();
  }

  function stopDub() {
    if (!dub) return;
    const d = dub;
    dub = null;
    d.timers.forEach(clearInterval);
    d.handlers.forEach(([ev, fn]) => d.video.removeEventListener(ev, fn));
    d.audio.pause();
    d.audio.removeAttribute("src");
    d.video.volume = d.prevVolume;
    report("stopped");
    render();
  }
})();
