// Runs in the page's own JS world (MAIN), where Brightcove's `videojs` lives.
// It only reads the current video's metadata and posts it to content.js.
// See docs/mylearn-discovery.md.
(() => {
  if (window.__colomboBridge) return;
  window.__colomboBridge = true;

  const TAG = "colomboracle-bridge";
  const seen = new WeakSet();
  let lastSent = "";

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
    const pick = (pred) => (mi.sources || []).find((s) => pred(s) && String(s.src || "").startsWith("https"));
    const hls = pick((s) => s.type === "application/vnd.apple.mpegurl");
    const mp4 = pick((s) => s.container === "MP4");
    const captions = (mi.textTracks || mi.text_tracks || [])
      .filter((t) => t.kind === "captions" || t.kind === "subtitles")
      .map((t) => ({ lang: t.srclang, label: t.label, src: String(t.src || "").replace(/^http:/, "https:") }));
    return {
      mediaId: `bc:${mi.id}`,
      name: mi.name || "",
      title: document.title.replace(/\s*-\s*Oracle MyLearn\s*$/, ""),
      duration: mi.duration || player.duration() || 0,
      hls: hls ? hls.src : null,
      mp4: mp4 ? mp4.src : null,
      captions,
      pageUrl: location.href,
      ...names(),
    };
  }

  function send(player) {
    const info = describe(player);
    if (!info) return;
    const key = [info.mediaId, info.pageUrl, info.module, info.video].join("|");
    if (key === lastSent) return;
    lastSent = key;
    window.postMessage({ source: TAG, type: "media", info }, location.origin);
  }

  function attach(player) {
    if (!player || seen.has(player)) return;
    seen.add(player);
    player.on("loadedmetadata", () => send(player));
    player.on("loadstart", () => send(player));
    player.on("dispose", () => {
      lastSent = "";
      window.postMessage({ source: TAG, type: "gone" }, location.origin);
    });
    send(player);
  }

  function scan() {
    const vjs = window.videojs;
    if (!vjs || !vjs.getPlayers) return;
    Object.values(vjs.getPlayers()).filter(Boolean).forEach(attach);
  }

  // MyLearn is a single-page app that rebuilds the player for each lesson.
  new MutationObserver(scan).observe(document.documentElement, { childList: true, subtree: true });
  window.addEventListener("message", (e) => {
    if (e.source === window && e.data && e.data.source === "colomboracle-content" && e.data.type === "hello") {
      lastSent = "";
      scan();
    }
  });
  scan();
})();
