# MyLearn discovery (M0)

Inspected 2026-12-06 on a logged-in session, read-only, using the course
*Oracle Agentic AI Foundations* (`/ou/course/oracle-agentic-ai-foundations/163240/273946`).
No account settings were changed. Signed tokens are deliberately not recorded here.

## Summary

| Question | Answer |
|---|---|
| Player | **Brightcove Player** (video.js v7 + Brightcove plugins: `bcCatalog`, `bcAnalytics`, playlist, quality menu). |
| Iframe? | **No.** The `<video>` is in the top-level page, so no `all_frames` and no extra iframe origin. |
| Element | `<video-js id="oudl_video_id">` → `<video id="oudl_video_id_html5_api" class="vjs-tech">` inside `#bcPlayerPlaceHolder` inside `#component-<componentId>`. |
| Playback | HLS through VHS/MSE (`video.src` is a `blob:` URL). Brightcove account `2985902027001`. |
| DRM | **None.** All sources are under `/clear/`; `player.eme` is false and `video.mediaKeys` is null. |
| Sources in `player.mediainfo.sources` | HLS v4 master (`manifest.prod.boltdns.net/.../hls/v4/clear/<acct>/<uuid>/6s/master.m3u8`), DASH, and **one progressive MP4** (1920×1080, ~3.2 Mbps, ~110 MB for 4:35) on `fastly-signed-…brightcovecdn.com`. |
| Separate audio | **Yes.** The HLS master has an `EXT-X-MEDIA TYPE=AUDIO` rendition (`en (Main)`, AAC `mp4a.40.2`) per variant, so we can pull the audio alone. |
| Cookies / auth | **Not needed.** The MP4 returned `206` to a Range request with `credentials:'omit'`; the HLS master also loads without cookies. Access is controlled by a `fastly_token` query param (opaque, 328 chars, no readable expiry), so URLs must be treated as short-lived and used right away. |
| Video ID | `player.mediainfo.id` (Brightcove video ID, e.g. `6398574799112`), plus `mediainfo.name` (e.g. `S1114463GC10_Course Intro`). The URL's last segment (`273946`) is the MyLearn component ID; the course ID is `163240`. **Cache key: `bc:<mediainfo.id>`.** |
| SPA? | **Yes** (Oracle JET). Picking another lesson changes the URL with no reload, and the **`<video>` element and the video.js player are destroyed and recreated**. The extension must watch for this and re-attach. |
| English captions | **Yes, human-made** (3Play Media, `static.3playmedia.com/.../threeplay_transcripts/<id>.vtt`), fetchable without cookies. This video has 79 cues with good sentence-level timing. |
| Spanish captions | Yes, an `Español` track (38 cues, most likely machine-translated, neutral Spanish). Its URL didn't load from the page through `fetch` (CORS/mixed `http`), but the player loads it. Useful as a reference for comparison only. |
| Other tracks | ~30 subtitle languages, a `thumbnails` WebVTT, and a "Transcript" side panel in the MyLearn UI. |
| Control bar | play, volume, ±10 s (`bc-ff-bb`), time, progress, playback rate, chapters, descriptions, **subs/caps** (`vjs-subs-caps-button`), quality, **audio** (`vjs-audio-button`), fullscreen. The controls auto-hide. |

## What this changes in the blueprint

1. **Getting the audio is the easy case.** The extension reads `player.mediainfo` from the
   page and sends the companion the HLS master URL plus the English VTT URL. The companion
   runs `ffmpeg -i master.m3u8 -map 0:a:0 -c copy audio.m4a` right away, before the token
   expires. This downloads only a few MB per lesson, with no screen capture and no
   tab audio capture.
2. **ASR becomes optional.** When the 3Play English VTT is present (expected on most
   Oracle University content), it is the source text. Whisper runs only to refine
   word timing inside each cue, or as a fallback when no English track exists.
   This saves GPU time and avoids recognition mistakes on jargon.
3. **The extension needs a MAIN-world script.** `videojs` and `player.mediainfo` live in the
   page's JS world, and content scripts run in an isolated world. Plan: a small
   `world: "MAIN"` script that reads `videojs.getPlayers()` and posts
   `{mediaId, name, hls, mp4, captions}` to the content script with `window.postMessage`.
4. **Re-attach on every lesson change.** Use a `MutationObserver` on
   `#mainSlotArea` (or the whole `body`) for a new `video-js` element, and hook
   the player's `loadedmetadata` event to re-read `mediainfo`.
5. **Button placement.** Add a video.js control-bar button right before
   `.vjs-subs-caps-button`, so it sits with the caption and audio menus and shows
   in fullscreen. A small badge over the top-left of the player is the fallback if
   the control-bar insert proves fragile.
6. **Playback.** Our Spanish track plays from a separate `<audio>` element served by the
   companion, synced to `video.currentTime`; the original volume is ducked via `player.volume()`.
   Injecting a real HLS audio rendition isn't worth it.

## Still unknown / to check later

- Whether every course uses the same player and has a 3Play English track (try 2–3
  other courses, including an older OCI one).
- How long a `fastly_token` stays valid (only matters if the companion retries later).
- Lab or "Skill Check" pages have no video. The extension stays idle there.
