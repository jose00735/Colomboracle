// Isolated-world content script: injects the "Doblar al español" button into the
// Brightcove control bar, asks the companion app for a dub, and plays the Spanish
// track in sync with the video while ducking the original audio.
(() => {
  const BRIDGE = "colomboracle-bridge";
  let media = null; // latest info from page-bridge.js
  let job = null; // { id, state, progress, trackUrl, error }
  let pollTimer = null;
  let dub = null; // { audio, video, timers, prevVolume }
  let subsOn = false; // Spanish script shown as subtitles in the player
  let settings = { duck: 0.1, autoDub: false, testSample: false };

  chrome.storage.local.get({ duck: 0.1, autoDub: false, testSample: false }).then((s) => (settings = s));
  chrome.storage.onChanged.addListener((ch) => {
    for (const [k, v] of Object.entries(ch)) settings[k] = v.newValue;
    if (ch.testSample) render();
    if (dub && ch.duck) dub.video.volume = dub.prevVolume * settings.duck;
  });

  // Is this tab the extension's background window that reads upcoming lessons?
  const role = chrome.runtime.sendMessage({ type: "role" }).catch(() => ({}));
  role.then((r) => r && r.collector && window.postMessage({ source: "colomboracle-content", type: "quiet" }, location.origin));

  // ---------- bridge ----------
  window.addEventListener("message", async (e) => {
    if (e.source !== window || !e.data || e.data.source !== BRIDGE) return;
    const r = await role;
    if (r && r.collector) {
      // look-ahead window: only report what this lesson is, no button, no playback
      if (e.data.type === "media") {
        window.postMessage({ source: "colomboracle-content", type: "quiet" }, location.origin);
        ask({ type: "collected", media: e.data.info });
      }
      return;
    }
    if (e.data.type === "lessons") {
      ask({ type: "lessons", info: e.data.info });
      return;
    }
    if (e.data.type === "media") {
      if (!media || media.mediaId !== e.data.info.mediaId) {
        stopDub();
        job = null;
        subsOn = false; // the subtitles belonged to the previous lesson's player
        clearInterval(pollTimer);
      }
      media = e.data.info;
      ask({ type: "seen", media });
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
    if (dub && dub.sample) {
      state = "playing-es"; text = "Prueba ✓"; title = "Sonando el audio de prueba. Clic para volver al original (Alt+E)";
    } else if (settings.testSample && !dub) {
      state = "ready"; text = "Probar audio"; title = "Modo prueba: reemplaza el sonido del video con ruido y pitidos (Alt+E)";
    } else if (dub) {
      state = "playing-es"; text = "ES ✓"; title = "Escuchando en español. Clic para volver al inglés (Alt+E)";
    } else if (job && job.state === "script") {
      state = subsOn ? "playing-es" : "ready";
      text = subsOn ? "Subtítulos ES ✓" : "Subtítulos en español";
      title = subsOn
        ? "Mostrando el guion en español como subtítulos. Clic para quitarlos (Alt+E)"
        : `Falta la voz${job.error ? ": " + job.error : ""}. Mientras tanto, clic para ver el guion como subtítulos (Alt+E)`;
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
    if (settings.testSample) return startSample();
    if (job && job.state === "ready") return startPlayback();
    if (job && job.state === "script") return toggleSubs();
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
      if (!["ready", "error", "script"].includes(job.state)) poll();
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
    if (job.state === "ready") return startPlayback(); // this video already had an audio
    if (job.state === "script") return toggleSubs(); // its Spanish script was ready already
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
      if (["ready", "error", "script"].includes(job.state)) {
        clearInterval(pollTimer);
        if (job.state === "ready" && settings.autoDub) startPlayback();
      }
    }, 1000);
  }

  // ---------- Spanish script as subtitles (while the voice isn't ready) ----------
  async function toggleSubs() {
    if (!media) return;
    if (subsOn) {
      subsOn = false;
      window.postMessage({ source: "colomboracle-content", type: "subs-off" }, location.origin);
      return render();
    }
    const r = await ask({ type: "subtitles", mediaId: media.mediaId });
    if (!r || !r.ok || !r.cues || !r.cues.length) {
      job = { ...(job || {}), state: "error", error: (r && r.error) || "No se pudo traer el guion en español" };
      return render();
    }
    subsOn = true;
    window.postMessage({ source: "colomboracle-content", type: "subs", cues: r.cues }, location.origin);
    report("subtitles");
    render();
  }

  // ---------- reports to the app's activity log ----------
  let lastResync = 0;
  function report(state, extra = {}) {
    if (!media) return;
    ask({ type: "event", event: { state, mediaId: media.mediaId, ...extra } });
  }

  // ---------- synced playback ----------
  // Test mode (extension options): play the app's noise-and-beeps sample instead of a
  // dub, looping, so it's obvious the video's own sound has been replaced.
  async function startSample() {
    const r = await ask({ type: "audio", path: "/sample.wav" });
    if (!r || !r.ok) {
      job = { state: "error", error: (r && r.error) || "No se pudo cargar el audio de prueba" };
      render();
      return;
    }
    job = { id: "sample", state: "ready", sample: true, b64: r.b64, type: r.type };
    startPlayback();
  }

  function blobUrl(b64, type) {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return URL.createObjectURL(new Blob([bytes], { type }));
  }

  // Something went wrong with the Spanish track: give the video its sound back and say why.
  function fail(why) {
    report("error", { detail: why });
    stopDub();
    job = { ...(job || {}), state: "error", error: why };
    render();
  }

  async function loadTrack() {
    if (job.b64) return blobUrl(job.b64, job.type);
    const r = await ask({ type: "audio", path: job.track });
    if (!r || !r.ok) {
      fail((r && r.error) || "No se pudo cargar la pista en español");
      return null;
    }
    return blobUrl(r.b64, r.type);
  }

  async function startPlayback() {
    const v = video();
    if (!v || !job || !(job.track || job.b64)) return;
    stopDub();
    const src = await loadTrack();
    if (!src || !job) return;
    const sample = !!job.sample;
    const audio = new Audio(src);
    audio.preload = "auto";
    audio.loop = sample;
    audio.playbackRate = v.playbackRate;
    const d = { audio, video: v, src, sample, prevVolume: v.volume, timers: [], handlers: [] };
    // where the audio should be for the video's current time (the sample loops)
    const target = () => (sample && audio.duration ? v.currentTime % audio.duration : v.currentTime);
    v.volume = d.prevVolume * settings.duck;

    const on = (ev, fn) => {
      v.addEventListener(ev, fn);
      d.handlers.push([ev, fn]);
    };
    const seek = () => {
      try { audio.currentTime = target(); } catch (_) {}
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
      const drift = Math.abs(audio.currentTime - target()) * 1000;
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
    audio.addEventListener("error", () => fail("No se pudo reproducir el audio en español"));
    report("started", sample ? { detail: "sample" } : {});

    dub = d;
    seek();
    if (!v.paused) audio.play().catch((e) => e && e.name !== "AbortError" && fail(`El navegador no dejó reproducir el audio (${e.name})`));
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
    URL.revokeObjectURL(d.src);
    d.video.volume = d.prevVolume;
    report("stopped");
    render();
  }
})();
