// Runs in the page's own JS world (MAIN), where Brightcove's `videojs` lives.
// It only reads the current video's metadata and posts it to content.js.
// See docs/mylearn-discovery.md.
(() => {
  if (window.__colomboBridge) return;
  window.__colomboBridge = true;

  const TAG = "colomboracle-bridge";
  const seen = new WeakSet();
  let lastSent = "";
  // In the extension's background window (look-ahead) videos must stay paused and silent.
  let quiet = false;

  function hush(player) {
    try {
      player.muted(true);
      player.pause();
    } catch (_) {}
  }

  // Every lesson in the course playlist, in order, with the URL that opens it.
  function lessons() {
    const txt = (e) => (e ? e.textContent.replace(/\s+/g, " ").trim() : "");
    const parts = location.pathname.split("/").filter(Boolean);
    const current = parts.pop() || "";
    const base = location.origin + "/" + parts.join("/") + "/";
    return {
      course: document.title.replace(/\s*-\s*Oracle MyLearn\s*$/, "").trim(),
      current,
      lessons: [...document.querySelectorAll("[id^='playlistComponent-']")].map((item) => {
        const id = item.id.replace("playlistComponent-", "");
        const mod = item.closest("oj-collapsible[id^='module-id-']");
        const head = mod && (mod.querySelector("[slot='header']") || mod.querySelector(".oj-collapsible-header-wrapper"));
        return { componentId: id, video: txt(item.querySelector("h3")), module: txt(head), url: base + id };
      }),
    };
  }

  // Course / module / video names, read from the MyLearn playlist (see docs/mylearn-discovery.md).
  function names() {
    const txt = (e) => (e ? e.textContent.replace(/\s+/g, " ").trim() : "");
    const course = document.title.replace(/\s*-\s*Oracle MyLearn\s*$/, "").trim();
    const comp = location.pathname.split("/").filter(Boolean).pop() || "";
    const item = document.getElementById("playlistComponent-" + comp) || document.querySelector("[id^='playlistComponent-'].compActive");
    const video = txt(item && item.querySelector("h3"));
    const mod = item && item.closest("oj-collapsible[id^='module-id-']");
    const head = mod && (mod.querySelector("[slot='header']") || mod.querySelector(".oj-collapsible-header-wrapper"));
    return { course, module: txt(head), video };
  }

  function describe(player) {
    const mi = player.mediainfo;
    if (!mi || !mi.id) return null;
    // Brightcove describes the same thing in several ways (application/x-mpegURL,
    // application/vnd.apple.mpegurl, container "MP4" or type video/mp4…): accept them all.
    const srcs = (mi.sources || [])
      .map((s) => ({ type: String(s.type || ""), container: String(s.container || ""), src: String(s.src || "").replace(/^http:/, "https:") }))
      .filter((s) => s.src.startsWith("https"));
    const hls = srcs.find((s) => /mpegurl/i.test(s.type) || /\.m3u8(\?|$)/i.test(s.src));
    const mp4 = srcs.find((s) => /^mp4$/i.test(s.container) || /video\/mp4/i.test(s.type) || /\.mp4(\?|$)/i.test(s.src));
    // For the app's log if no address fits: format and server only, never the signed link.
    const sourceTypes = (mi.sources || []).map((s) => {
      let host = "";
      try { host = new URL(String(s.src || "")).host; } catch (_) {}
      return [s.type, s.container, s.key_systems ? "DRM" : "", host].filter(Boolean).join(" · ");
    });
    const captions = (mi.textTracks || mi.text_tracks || [])
      .filter((t) => t.kind === "captions" || t.kind === "subtitles")
      .map((t) => {
        // Brightcove lists an http:// and an https:// link, each signed on its own: rewriting
        // the http one to https breaks the signature (HTTP 400). Use the https one as listed.
        const alt = (t.sources || []).map((s) => String(s.src || "")).find((u) => u.startsWith("https:"));
        const src = String(t.src || "");
        return { lang: t.srclang, label: t.label, src: src.startsWith("https:") ? src : alt || src.replace(/^http:/, "https:") };
      });
    return {
      mediaId: `bc:${mi.id}`,
      name: mi.name || "",
      title: document.title.replace(/\s*-\s*Oracle MyLearn\s*$/, ""),
      duration: mi.duration || player.duration() || 0,
      hls: hls ? hls.src : null,
      mp4: mp4 ? mp4.src : null,
      sourceTypes,
      captions,
      pageUrl: location.href,
      ...names(),
    };
  }

  // The player knows the video's id (loadstart) before its sources and captions arrive:
  // wait for them (every 0.5 s, up to 15 s), and send again whenever more is known.
  function send(player, tries = 0) {
    const info = describe(player);
    if (!info) return;
    const ready = info.hls || info.mp4 || info.captions.length;
    if (!ready && tries < 30) {
      setTimeout(() => send(player, tries + 1), 500);
      return;
    }
    const key = [info.mediaId, info.pageUrl, info.module, info.video, info.hls ? 1 : 0, info.mp4 ? 1 : 0, info.captions.length].join("|");
    if (key === lastSent) return;
    lastSent = key;
    window.postMessage({ source: TAG, type: "media", info }, location.origin);
    window.postMessage({ source: TAG, type: "lessons", info: lessons() }, location.origin);
  }

  function attach(player) {
    if (!player || seen.has(player)) return;
    seen.add(player);
    if (quiet) hush(player);
    player.on("play", () => quiet && hush(player));
    player.on("loadedmetadata", () => send(player));
    player.on("loadeddata", () => send(player));
    player.on("loadstart", () => send(player));
    player.on("dispose", () => {
      lastSent = "";
      subsTrack = null;
      before = null;
      window.postMessage({ source: TAG, type: "gone" }, location.origin);
    });
    send(player);
  }

  // The Spanish script as a text track of the Brightcove player. The cues are added one by
  // one (MyLearn's security policy doesn't let the player load a blob: link). null removes it
  // and turns back on whatever subtitles were showing before.
  let subsTrack = null;
  let before = null;
  function showSubs(cues) {
    const vjs = window.videojs;
    const player = vjs && vjs.getPlayers && Object.values(vjs.getPlayers()).filter(Boolean)[0];
    if (!player) return;
    const all = player.textTracks();
    const isText = (t) => t.kind === "subtitles" || t.kind === "captions";
    if (subsTrack) {
      subsTrack.mode = "disabled";
      all.removeTrack(subsTrack);
      subsTrack = null;
      if (before) before.mode = "showing";
      before = null;
    }
    if (!cues) return;
    for (let i = 0; i < all.length; i++) if (isText(all[i]) && all[i].mode === "showing") before = all[i];
    subsTrack = player.addTextTrack("subtitles", "Español (Colomboracle)", "es");
    for (const c of cues) subsTrack.addCue(new window.VTTCue(c.start, c.end, c.text));
    for (let i = 0; i < all.length; i++) if (isText(all[i])) all[i].mode = all[i] === subsTrack ? "showing" : "disabled";
  }

  function scan() {
    const vjs = window.videojs;
    if (!vjs || !vjs.getPlayers) return;
    Object.values(vjs.getPlayers()).filter(Boolean).forEach(attach);
  }

  // MyLearn is a single-page app that rebuilds the player for each lesson.
  new MutationObserver(scan).observe(document.documentElement, { childList: true, subtree: true });
  window.addEventListener("message", (e) => {
    if (e.source !== window || !e.data || e.data.source !== "colomboracle-content") return;
    if (e.data.type === "hello") {
      lastSent = "";
      scan();
    } else if (e.data.type === "subs" || e.data.type === "subs-off") {
      showSubs(e.data.type === "subs" ? e.data.cues : null);
    } else if (e.data.type === "quiet") {
      quiet = true;
      const vjs = window.videojs;
      if (vjs && vjs.getPlayers) Object.values(vjs.getPlayers()).filter(Boolean).forEach(hush);
    }
  });
  scan();
})();
