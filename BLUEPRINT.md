# Colomboracle — Blueprint

Local Spanish ("Spanglish") dubbing for videos on **mylearn.oracle.com**.
A Chrome extension adds a **Doblar al español** button to the video player. A local Rust companion app transcribes the English audio, translates it into natural neutral Latin American Spanish while keeping technical terms in English, and narrates it with a warm female voice with a Colombian (Bogotá) accent. The Spanish track plays in sync with the video, and the original audio is muted or turned down.

Everything runs on your machine. No audio or text goes to a cloud service.

---

## 1. Architecture

```
┌──────────────────────────── Chrome ────────────────────────────┐
│  mylearn.oracle.com tab                                         │
│   ├─ content script: finds <video>, injects the button,         │
│   │   plays the Spanish track in sync, ducks the original audio │
│   ├─ service worker (MV3): talks to the companion, caches state │
│   ├─ popup: quick toggle, progress                              │
│   └─ options page: settings (voice, mix, glossary, server port) │
└───────────────┬─────────────────────────────────────────────────┘
                │ HTTP + WebSocket on 127.0.0.1:<port>, pairing token
┌───────────────▼──────────── Colomboracle (Rust) ───────────────┐
│  cpui desktop UI (Spider-Man palette)                           │
│  axum server: /jobs, /jobs/{id}/events (WS), /tracks/{id}.ogg   │
│  Job pipeline:                                                  │
│   1. Get audio  ──► 2. ASR (English + timestamps)               │
│   3. Segment    ──► 4. LLM translation (Spanglish, glossary)    │
│   5. TTS (es-CO female)  ──► 6. Fit to timing ──► 7. Mix/encode │
│  Cache: %APPDATA%/Colomboracle/cache/<video-id>/                │
│  Model runtimes: whisper.cpp (in-process), llama.cpp server,    │
│                  TTS worker (Python sidecar or ONNX)            │
└─────────────────────────────────────────────────────────────────┘
```

**Why a localhost server and not Native Messaging:** Native Messaging limits a host-to-extension message to 1 MB, and it is awkward for streaming progress and audio. A localhost server bound to `127.0.0.1` handles audio files and live progress easily. We protect it with a pairing token (shown in the app and pasted into the extension once) and a strict `Origin` check: only the extension ID is allowed.

---

## 2. Phase 0 — Discovery on mylearn.oracle.com (needs your login)

I can't build a reliable integration until I see how the player works. With your permission, I'll use Claude in Chrome in your logged-in session and check the following. I'll only observe; I won't change any account settings.

| Question | Why it matters |
|---|---|
| Which player is used (Kaltura, Brightcove, video.js, custom)? Is the `<video>` in an iframe, and what is that iframe's origin? | Decides where the content script runs (`all_frames`, extra host permissions). |
| What is the media source: a progressive MP4, HLS (`.m3u8`), or DASH? Is it DRM-protected (EME/Widevine)? | Decides how we get the audio (see Phase 3). DRM rules out downloading the stream. |
| Do the segment URLs need cookies or signed tokens? | Decides whether the companion can download them directly or the extension must pass the bytes. |
| Is there a stable video ID in the URL, DOM, or player config? | Cache key, so each video is only dubbed once. |
| Is it a single-page app (route changes without reloads)? | We need a `MutationObserver` or route hook to re-inject the button. |
| Are English captions/transcripts available (VTT tracks)? | If yes, we can skip or check the ASR step, which gives better timing and accuracy. |
| What does the Content-Security-Policy allow? | Content scripts aren't blocked by page CSP, but injected UI and audio playback must be built with that in mind. |
| Where do the player controls live, and how are they styled? | Button placement and styling. |

**Deliverable:** `docs/mylearn-discovery.md` with selectors, media flow, and screenshots.

> Personal use only: the dubbed audio stays in a local cache and is never redistributed. Check Oracle MyLearn's terms of use for your account.

---

## 3. Phase 1 — Local model bake-off

We pick the models by testing them, not by reputation. I'll prepare a test set of 5–10 MyLearn clips of 1–2 minutes each (OCI, Database, Java, with lots of jargon), and each candidate is scored on them.

### 3.1 Speech-to-text (English)

| Candidate | Runtime | Notes |
|---|---|---|
| **Whisper large-v3-turbo** (default) | `whisper-rs` (whisper.cpp) in-process, CUDA/Vulkan/CPU | Fast and accurate; gives word timestamps. |
| Whisper large-v3 | same | Slightly more accurate, about 4× slower. |
| distil-whisper / faster-whisper | CTranslate2 sidecar | Fallback if whisper.cpp is slow on your hardware. |

If the page has English captions, they are used as the source text, and Whisper is used only for timing.

### 3.2 Translation EN → neutral Latin American "Spanglish"

Dedicated MT models (NLLB, MADLAD, Opus-MT) translate *everything* and can't follow rules like "keep `tenancy` in English", so we use an **instruction-tuned local LLM** served by llama.cpp (`llama-server`, OpenAI-compatible API) or Ollama.

| Candidate (GGUF, Q4_K_M–Q6_K) | VRAM / RAM needed (approx.) | Notes |
|---|---|---|
| **Qwen3 14B** | ~10–12 GB | Strong multilingual quality, follows JSON output reliably. Default if you have a 12–16 GB GPU. |
| Qwen3 32B / Gemma 3 27B | ~20–24 GB | Best quality; for 24 GB GPUs, or slow on CPU. |
| Gemma 3 12B | ~9 GB | Good Spanish, natural phrasing. |
| Qwen3 8B / Llama 3.1 8B | ~6 GB | Low-end fallback. |

(Before we lock this in, I'll check for newer open-weight releases. This list reflects what I know as of my training data.)

**Spanglish policy, enforced by the prompt and a glossary:**
- **Keep in English:** Oracle product and service names (Autonomous Database, OCI, Exadata, GoldenGate), on-screen UI labels exactly as the learner sees them ("click **Create Bucket**"), CLI commands, code, SQL keywords, acronyms, and common industry jargon that Latin American engineers say in English (*deploy, bucket, tenancy, compartment, cluster, backup, workload, pipeline, endpoint*).
- **Translate:** explanations, connecting words, and anything a Latin American instructor would naturally say in Spanish.
- **Tone:** neutral Latin American Spanish (*ustedes*, "computadora", "revisar"; no country-specific slang such as "checar", "ahorita", "chévere"), friendly and instructive, because the voice is Colombian.
- **Length:** aim for at most ~110% of the English syllable count, so the dub fits the timing.
- **Output:** strict JSON per segment, `{id, es, keep_en_spans:[...]}`, validated and retried if invalid.
- **Context:** we send a sliding window of the previous and next segments, plus the video title, for consistent terms.
- The glossary is editable in the extension options and the app (`glossary.toml`).

**Scoring:** blind A/B ratings by you (1–5 for naturalness, correctness, and the Spanglish balance), plus an automatic check that glossary terms were kept.

### 3.3 Text-to-speech: female, warm, Colombian accent

| Candidate | License | Notes |
|---|---|---|
| **Chatterbox Multilingual** (Resemble AI) | MIT | Supports Spanish, zero-shot voice cloning, and an emotion/"exaggeration" control for warmth. Top candidate. |
| **F5-TTS** with a Spanish fine-tune | check per checkpoint | Very natural; cloning from a ~10 s reference clip. |
| XTTS-v2 (Coqui) | CPML, **non-commercial** | Good cross-lingual cloning; fine for personal use only. |
| Kokoro (`ef_dora`) | Apache-2.0 | Very fast, ONNX, but a neutral/Spain accent rather than Latin American. Fallback. |
| Piper `es_MX` voices | MIT | Real-time on CPU but robotic, and the available voices may not be female. Last resort. |

**The voice:** the accent comes from the **reference clip** used for cloning. Decided 2026-12-06: we use a female speaker from Google's *Crowdsourced high-quality Colombian Spanish* dataset (OpenSLR SLR72, CC BY-SA 4.0, volunteers recorded for TTS). The user shortlisted two speakers: **A = `cof_01523`** and **B = `cof_02484`**. For each, `voices/narradora_co_{a,b}.wav` (~20–23 s, for XTTS-style multi-reference) and `voices/narradora_co_{a,b}_short.wav` (~7–8 s, for Chatterbox/F5, which want ≤10–12 s) are built from her cleanest declarative sentences (no questions, no clipping), with transcripts in `narradora_co_{a,b}.json`. The M1 bake-off picks the final one, and keep the attribution in `voices/ATTRIBUTION.md`. Personal use only. We will not clone a celebrity or anyone without consent.

**English words inside Spanish sentences:** Spanish-mode TTS often mispronounces "bucket" or "Autonomous Database". The plan:
1. Split each sentence at the `keep_en_spans` boundaries.
2. Synthesize the English spans with the same cloned voice in English mode, which gives the natural accented-English pronunciation a Latin American engineer would use.
3. Join the pieces with 30–60 ms crossfades.

If this sounds choppy in testing, we fall back to phonetic respelling of English terms ("báket"), driven by a lexicon.

### 3.4 Target hardware: AMD Radeon RX 6800 XT (16 GB VRAM), 32 GB RAM, Windows

AMD means **no CUDA**, and that drives the runtime choices:

| Stage | GPU path on this machine | Status |
|---|---|---|
| ASR (whisper.cpp) | **Vulkan** backend | Works well on RDNA2. |
| LLM (llama.cpp) | **Vulkan** (default) or HIP/ROCm for Windows (gfx1030 is supported by the HIP SDK) | Works well; benchmark both. |
| TTS (PyTorch models) | **Weak spot.** PyTorch ROCm on native Windows mainly targets RDNA3/4; DirectML (`torch-directml`) is incomplete and slow for these models. | Needs testing in M1. |

**TTS options, in the order we'll try them:**
1. **ONNX Runtime + DirectML** for a TTS model with an ONNX export (Kokoro has one; we'll check for Chatterbox/F5 ONNX exports). This runs natively on Windows with AMD.
2. **Chatterbox / F5-TTS on CPU.** Slower, but the 6800 XT is busy with the LLM anyway. Synthesis runs in a pipeline (segment N is synthesized while segment N+1 is being translated).
3. **WSL2 or a Linux dual-boot with ROCm** (the 6800 XT is officially supported by ROCm on Linux) if quality needs a PyTorch model on the GPU.

**Memory budget:** VRAM (16 GB) is the limit; 32 GB of system RAM is comfortable. The LLM and the TTS model can stay loaded together (TTS on CPU/DirectML uses system RAM), so segments stream through translate → synthesize without reloads. Whisper runs first and is unloaded before the LLM takes the GPU. LLM default: **Qwen3 14B Q4_K_M (~9 GB VRAM)**, fully on the GPU, with Gemma 3 12B as the alternative. A 27B–32B model would only fit by splitting layers between GPU and RAM, which is much slower; we'll benchmark Gemma 3 27B that way only if 14B quality isn't good enough.

Expected: about 3–6 minutes to dub a 10-minute video, depending on which TTS path wins.

**Deliverable:** `bench/` with scripts, sample outputs, a scoring sheet, and the chosen model set written to `models.toml`.

---

## 4. Phase 2 — Rust companion core

Cargo workspace:

```
colomboracle/
├─ Cargo.toml                    (workspace, edition 2024, Rust ≥ 1.89 for cpui)
├─ crates/
│  ├─ core/        job model, config (TOML), cache, glossary, errors
│  ├─ pipeline/    stage traits + implementations
│  │   ├─ fetch.rs     HLS/MP4 download (reqwest + m3u8-rs) or receive uploaded audio
│  │   ├─ decode.rs    ffmpeg (bundled binary, run as a subprocess) → 16 kHz mono WAV
│  │   ├─ asr.rs       whisper-rs
│  │   ├─ segment.rs   merge words into speech units (pauses, punctuation, ≤ 12 s)
│  │   ├─ translate.rs llama.cpp HTTP client, JSON schema validation, retries
│  │   ├─ tts.rs       TTS worker client (JSON-RPC over stdio or localhost)
│  │   ├─ fit.rs       time-fit: speed up ≤ 1.25× (rubberband / ffmpeg atempo), borrow silence
│  │   └─ mix.rs       render the full Spanish track → Opus/OGG + segments.json
│  ├─ server/      axum: REST + WebSocket progress, token auth, Origin allow-list
│  ├─ runtime/     launches/supervises llama-server and the TTS worker; model downloads + SHA checks
│  └─ app/         cpui UI (binary)
├─ workers/tts/    Python sidecar (uv-managed venv) unless an ONNX path proves good enough
├─ extension/      Chrome MV3 extension
├─ theme/tokens.json             single source of truth for colors → Rust consts + CSS vars
├─ bench/  docs/  voices/
```

**Job flow and API**
- `POST /jobs {video_id, source: {m3u8_url | mp4_url | upload}, title, captions_vtt?}` → `{job_id}`
- `WS /jobs/{id}/events` → `{stage, progress, eta, message}`
- `GET /tracks/{video_id}.ogg` (supports Range requests) and `GET /tracks/{video_id}/segments.json`
- `GET /health`, `GET /config`, `PUT /config`
- **Progressive delivery:** segments are synthesized in playback order, so you can start watching after the first ~30 s of the dub is ready while the rest is still being processed.

**Cache:** keyed by `video_id` and a hash of (models, glossary, voice). Changing the voice or glossary triggers a re-dub; otherwise it's instant.

**Timing strategy (the hardest quality problem):**
1. The LLM is asked for concise Spanish (length budget per segment).
2. TTS generates the segment → measure its duration against the English slot.
3. If it's too long: use the following pause, then time-stretch up to 1.25×. If it's still too long, ask the LLM for a shorter version (one retry), then let it overflow and push later segments back slightly.
4. If it's shorter, it's placed at the segment start and the gap is left as silence.

---

## 5. Phase 3 — Getting the audio (decided by Phase 0)

| Option | When | How |
|---|---|---|
| **A. Direct stream fetch** (preferred) | MP4/HLS without DRM | The content script reads the player config or `performance` entries for the media URL; the service worker sends it to the companion. If segments need cookies, the extension downloads them with `fetch` (`credentials: 'include'`) and uploads them. |
| **B. Captions + TTS only** | English VTT exists | No audio is needed for transcription; we still need the duration and timing, which the VTT has. |
| **C. Tab capture** (fallback) | DRM or opaque player | `chrome.tabCapture` in an offscreen document records the tab audio while the video plays (muted for you). This runs in real time: a 10-minute video takes 10 minutes. |

---

## 6. Phase 4 — Chrome extension (MV3, TypeScript + Vite)

```
extension/
├─ manifest.json        host_permissions: https://mylearn.oracle.com/* (+ player iframe origin),
│                       http://127.0.0.1/*; permissions: storage, offscreen, tabCapture (only if C)
├─ src/content/         player detection, button, sync engine, mixer
├─ src/background/      service worker: companion client, job state, token
├─ src/popup/           status + toggle
├─ src/options/         settings page
└─ src/ui/theme.css     generated from theme/tokens.json
```

**Button:** placed in the player control bar (or floating over the player's top-right if the bar can't be reached), with a Shadow DOM so the page's CSS can't affect it. States: `Doblar al español` → `Procesando 42%` → `Español ●` (toggle on/off) → `Error ↻`.

**Sync engine (content script):**
- A Web Audio `AudioContext` plays the Spanish track, or an `<audio>` element when buffering through Range requests is simpler.
- Keeps it locked to `video.currentTime` on `play`, `pause`, `seeking`, `ratechange`, and `waiting`, plus a drift check every 250 ms that corrects when the gap is over 80 ms.
- The original audio is ducked (default 10%, adjustable from 0–100%) through `video.volume`, so nothing is changed on the page itself.
- Keyboard shortcut (e.g. `Alt+E`) toggles between the English and Spanish tracks.

**Options page:** companion URL and pairing token, connection test, voice (pick a reference / preview), voice speed and warmth, original-audio mix, Spanglish level (Más español ↔ Más inglés), glossary editor, cache management, auto-dub when a video opens.

---

## 7. Phase 5 — UI design: cpui with Spider-Man colors

**cpui** (DEEIX-AI/cpui) is an immediate-mode, CPU-rendered Rust GUI (winit + softbuffer, shadcn/Tailwind-style chained styling like `.p(24).gap(12)`, 40+ widgets, light and dark themes). We follow its conventions: `App::ui`, Card/Sidebar/Tabs/Sheet/Toast, and theme tokens.

> Risk: cpui is at v0.1.x and requires Rust 1.89+. If we run into a missing widget we need (waveform, audio preview), we draw it with cpui's `Canvas`. If cpui turns out to block us, the fallback is egui, with the same tokens.

**Palette** (inspired by the colors only; no Marvel logos, names, or artwork, for trademark reasons):

| Token | Hex | Use |
|---|---|---|
| `spider-red` | `#D7263D` | primary buttons, active state, progress |
| `spider-red-deep` | `#9E1B2B` | hover/pressed, header band |
| `spider-blue` | `#1F3A93` | secondary surfaces, selected sidebar item |
| `spider-blue-night` | `#0C1633` | dark background |
| `spider-blue-ink` | `#16224A` | cards on dark |
| `web-line` | `#2A3A6B` | borders, subtle web pattern |
| `lens-white` | `#F5F7FF` | text on dark, "eye" highlights |
| `ok` / `warn` | `#2EB872` / `#F2B134` | status |

- A dark theme by default (night-blue background, red accents) and a light theme (white with blue/red).
- Text contrast checked against WCAG AA (≥ 4.5:1); red is never the only signal of an error state.
- A thin web-line pattern drawn on the Canvas in headers. Subtle, not on every surface.
- The same `tokens.json` generates `theme.rs` (cpui theme) and `theme.css` (extension), so the button, settings page, and app always match.

**App screens:**
1. **Dashboard:** companion status, connected extension, GPU/RAM use, job queue with progress per stage.
2. **Biblioteca:** dubbed videos (title, duration, models used), play or compare EN and ES, re-dub, delete.
3. **Voz:** reference clips, preview sentence, warmth/speed, Spanglish test sentence.
4. **Glosario:** keep-in-English terms, forced translations, pronunciation hints.
5. **Modelos:** installed models, download/verify, which ones are active.
6. **Ajustes:** port, pairing token (QR/copy), cache location and size, start with Windows.

---

## 8. Phase 6 — Packaging

- **Windows first** (your platform). The app is packaged with `cargo-packager` or WiX as an MSI, bundling ffmpeg, llama-server, and whisper models fetched on first run with checksums.
- The TTS Python worker is installed by the app on first run through `uv`, with a pinned lockfile (ONNX Runtime DirectML or CPU build, per the M1 result). llama.cpp and whisper.cpp ship as Vulkan builds.
- The extension is loaded unpacked for development and could later be packed (`.crx`) for personal use; it isn't published to the Chrome Web Store.

---

## 8.1 Model manager (`crates/colombo-models`) — built 2026-12-06

Models are big (up to 9 GB) and the network can be very lossy, so downloads are designed to halt and continue later:

- **Resumable, segmented downloads.** Each file is split into 16 MiB chunks fetched over 4 parallel HTTP `Range` connections (several connections keep throughput up under packet loss). Data is `fsync`ed every 4 MiB and only then recorded in `<file>.part.json`, so progress survives app closes, crashes and power cuts.
- **Never gives up by default.** Stalled connections (30 s with no data) are dropped and retried; failures back off exponentially with jitter up to 60 s, honour `Retry-After`, and reset after any progress. Mirrors rotate after repeated failures. Permanent errors (404, wrong size) stop after a few tries instead of looping forever. `give_up_after` can cap retries.
- **Verified.** Every file is checked against the catalog SHA-256 (`models.toml`) before it is installed; a mismatch restarts once, then errors.
- **Configurable storage.** `models_dir` in `%APPDATA%\Colomboracle\config\config.toml` (default `%LOCALAPPDATA%\Colomboracle\data\models`). Changing it can move existing models and paused downloads (rename on the same drive; copy + SHA-256 check + delete across drives).
- **Export / import as `.zip`.** Stored (uncompressed), Zip64, with a `colomboracle-export.json` manifest. Export re-hashes while copying; import only extracts listed files, rejects path traversal, checks every SHA-256 (and against the catalog when the model is known), and cleans up on failure.
- **Locking.** One operation per model at a time, across processes; relocation waits for everything else.
- CLI: `colombo-models config | set-dir <path> [--move] | list | download <id>… | verify | remove <id> | export [ids] -o file.zip | import file.zip [--force]`. Ctrl+C pauses. The cpui **Modelos** screen will call the same library.
- Tests (`tests/resilience.rs`) run against a local server that cuts connections, stalls, returns 503s and ignores `Range`.

## 8.2 Installer, app shell and extension — built 2026-12-06

- **`dist/Colomboracle-Setup-<ver>.exe`**, built by `tools/build-installer.ps1` (runs the tests, builds release, embeds the payload). A single per-user installer written in Rust with cpui (no Inno/NSIS/WiX needed, no admin): installs to `%LOCALAPPDATA%\Programs\Colomboracle` (changeable), lets you choose the models folder, adds Start Menu (+ optional desktop) shortcuts and an *Apps & features* entry, and copies itself as `uninstall.exe`. Uninstall keeps downloaded models unless you tick the box, and only deletes what Colomboracle created.
- **Desktop app `Colomboracle.exe`** (`crates/colomboracle`): Modelos screen (download/pause/resume with live progress and network-retry notes, change folder with move, export/import `.zip`, remove) and **Acerca de** with **Reinstalar extensión**, which writes a fresh copy of the extension embedded in the app to `%LOCALAPPDATA%\Colomboracle\data\extension`, copies the path, opens `chrome://extensions` and Explorer, and lists the steps. `Colomboracle.exe --install-extension` does the same without UI (used by the installer); `--about` opens on Acerca de.
- **Chrome can't be installed into silently.** Off-store extensions can only be added with *Developer mode → Load unpacked* (Chrome 137+ also dropped `--load-extension`, and registry/policy force-installs only work for Web Store items or managed PCs). So the user clicks *Load unpacked* once. The manifest `key` pins the ID to `kjefihkdlofoohdnifgondlfdlfngcop`, so later reinstalls are just ⟳ Reload and settings survive. The private key is `keys/extension.pem` (git-ignored; back it up).
- **Extension MVP** (`extension/`): MAIN-world bridge reads `player.mediainfo`; content script injects the *Doblar al español* button before the captions button, re-attaches when the SPA rebuilds the player, plays the companion's track in an `<audio>` element synced to the video (drift > 80 ms corrected every 250 ms), ducks the original volume, `Alt+E` toggles. Background worker calls the companion on `127.0.0.1:47800` with `Authorization: Bearer <pairing token>`: `GET /health`, `POST /jobs`, `GET /jobs/{id}`, `GET /jobs?mediaId=`. The companion server itself is M3 and doesn't exist yet, so today the button reports that the app isn't reachable.

## 8.3 Estado panel, companion server and icon (v0.2.0)

- **Estado** is the app's first screen: app/server status, Chrome extension (connected, version, last contact, rejected pairing attempts), system and app memory, the **pairing code** (show/copy/regenerate), models per role (installed; *loaded* stays "No cargado" until the M2 engines exist), recent dub jobs as a 5-step tracker (Pedido recibido → Transcripción → Traducción → Voz → Sincronía), and a filterable **activity log** (also written to `%LOCALAPPDATA%\Colomboracle\data\logs\colomboracle.log`).
- **Companion server** (start of M3) on `127.0.0.1:47800`: `GET /health`, `POST /jobs`, `GET /jobs/{id}`, `GET /jobs?mediaId=`, `POST /events`. Requires `Authorization: Bearer <pairing code>` (stored in `app.toml`) and refuses any `Origin` other than the extension. Jobs fetch the English 3Play captions (with retries), validate WebVTT, and cache `captions_en.vtt` + `segments_en.json` under `%LOCALAPPDATA%\Colomboracle\data\cache\<mediaId>`; they stop honestly at translation until M2.
- The extension sends its version (`X-Colomboracle-Ext`) and playback events (`started`, `synced` with drift, `resync`, `stopped`, `error`) so sync shows up in the log.
- **Icon:** an original Spider-Man-style mask drawn by `tools/make_icon.py` (exe icon via `winresource`, window icon, sidebar logo, extension icons). Personal use only: the mask design is Marvel's, so don't publish it to a store.

## 8.4 Audio library, manual MP3s, test sample (v0.3.0)

- **One audio per video, never dubbed twice.** Finished dubs (WAV) are converted with **ffmpeg** to mono MP3 96 kbps and stored as `%LOCALAPPDATA%\Colomboracle\dataudios\<Course>\<Course - Module - Video>.mp3`, indexed by media id in `library.json` and ID3-tagged with the media id (`COLOMBORACLE_MEDIA_ID`), course, module and page URL. A dub request for a video that already has an audio returns it right away.
- **Names** come from the MyLearn page: course = page title, module = the playlist section (`oj-collapsible#module-id-*`), video = the active playlist item (`#playlistComponent-<id> h3`). The extension reports every video it sees (`POST /videos`), kept in `cache/videos.json`.
- **Manual MP3** (extension options): choose a seen video and an MP3. `PUT /library/{mediaId}/audio` validates it is an MP3, tags and names it like a dub (`source: manual`).
- **Export/import** (app → Audios): zip of everything or one course, stored, with `colomboracle-audios.json` manifest (entries + SHA-256). Import checks hashes, skips identical audios and only replaces differing ones when asked.
- **ffmpeg** is fetched by the app itself: the pinned gyan.dev 9.1 essentials build (`ffmpeg-9.1` in models.toml, SHA-256 pinned, GitHub mirror) is downloaded with the resumable downloader when ffmpeg isn't on the PC, retried every 10 min if it fails, and `ffmpeg.exe` is unpacked next to it. It is hidden from the Modelos list.
- **Playback**: the page can't send the pairing code, so the background worker fetches the MP3 and the content script plays it from a `blob:` URL (also avoids Chrome's local-network block for public sites).
- **Test sample** (extension options): 20 s of noise with a beep every second and a chirp every 4 s (`GET /sample.wav`). "Escuchar aquí" previews it; "Modo prueba" makes the video button play it looped in place of the dub, so it's obvious the original sound was replaced.
- Dev overrides for a second copy: `COLOMBORACLE_PORT`, `COLOMBORACLE_AUDIOS`, `COLOMBORACLE_CONFIG`; `--audios` opens on the Audios screen.

## 8.5 Look-ahead: preparing lessons in advance (v0.4.0)

- **Setting** (extension options): when a lesson opens, prepare the *next N videos* (default **3**), *the rest of the module*, *the whole course*, or nothing. The popup also has one-off buttons: **Este módulo** / **Todo el curso**.
- **Why a background window:** MyLearn only reveals a lesson's Brightcove video (and its signed caption link) when the lesson page is open; the course API needs MyLearn's own login token, which we don't touch. So the extension opens upcoming lessons one at a time in a **minimized window**, with the player paused and muted (`quiet` mode in page-bridge), reads the video details, closes the window when done. Non-video lessons (Skill Checks, readings) time out after 30 s and are skipped for the browser session. Opening a lesson this way may count as "started" in MyLearn's history.
- The lesson list comes from the page's playlist (`[id^=playlistComponent-]`, module from `oj-collapsible[id^=module-id-]`); lesson URL = course path + component id.
- Lessons the app already has (audio or any job, per `GET /videos` → `hasAudio`/`hasJob`) are not opened again.
- **App queue:** `POST /jobs` with `prefetch: true`. The captions are fetched and cached **immediately** (signed links expire); the heavy steps (translation → voice → MP3) go to a queue saved in `cache/queue.json`, run by a single worker, one job at a time (one GPU), **the video you're watching first** (a queued look-ahead job is promoted when you open it). Until M2 the heavy step parks look-ahead jobs as "Espera el motor (M2)"; they stay in `queue.json` and run once the engines exist.
- Estado → Doblajes shows queue counts, an "Anticipado" badge, "Quitar" per queued job and "Limpiar terminados".
- Dev overrides: `COLOMBORACLE_CACHE` (cache/queue folder); caption links on `http://127.0.0.1` are fetched as-is for local tests.

### 8.6 Con el celular (0.5.0)

For internet too bad to download the models at home. **Modelos → Con el celular**:
1. *Antes de salir*: each missing model shows a QR with its official URL (from `models.toml`), size and a copy button; the phone downloads it on a better network.
2. *De vuelta en casa*: the files are copied to the PC by USB and picked with **Importar archivos descargados…** (`.gguf`, `.bin`, `.zip`). Each file is matched to the catalog by name (or by size if renamed), its size and SHA-256 are checked before anything is touched, then it is renamed into the store (same drive) or copied via `<name>.import` and swapped in (other drive; the original stays). The model is registered (`source = "import"`) once all its files are present. A file that fails a check is left as it was.

(No network receiver: an early version served an upload page on the LAN, removed because it pushed the file over Wi-Fi.)

### 8.7 Engines: Whisper and translation (0.6.0)

- **Engines are catalog entries** (role `engine`, shown in Modelos as "Motor", downloadable or importable like any model, SHA-256 checked): `whisper-cpp-b5907` (official `whisper-bin-x64.zip`, CPU; whisper.cpp publishes no Windows Vulkan build, and a Ryzen 9 5950X runs large-v3-turbo several times faster than real time) and `llama-cpp-b13041-vulkan` (official `llama-…-bin-win-vulkan-x64.zip`). On first use the zip is unpacked to `<models>/<id>/bin/` (`engines.rs`). Every engine process is put in a Windows job object with kill-on-close, so it dies with the app.
- **Spanish script source** (Estado → *Guion en español*, `app.toml: spanish_from_mylearn`, default on): if the video has MyLearn Spanish captions they become the script (`segments_es_mylearn.json`, `captions_es.vtt`) with no transcription or translation; otherwise, or with "Siempre con la IA", the AI path runs.
- **Transcription** (`asr.rs`): English captions when present; otherwise ffmpeg pulls only the HLS audio rendition right away (signed links expire) to `audio_en.wav` (16 kHz mono), then `whisper-cli -l en -oj` (one at a time, up to 16 threads) → `segments_en.json`. A saved Whisper transcript is reused.
- **Translation** (`translate.rs`, in the queue): `llama-server` on `127.0.0.1:47821`, model fully on the GPU (`-ngl 99 -c 8192`), Qwen3 14B if installed else Gemma 3 12B. Batches of 16 cues with the previous 4 as context; the answer is forced by a JSON schema to exactly one line per cue (timing kept); a failing batch is retried, then done line by line. Output `segments_es_ia.json` + `captions_es.vtt`. The model is unloaded when the queue empties.
- **Voice** is next: jobs stop (or wait, if prepared in advance) at step 4 with the Spanish script saved.

## 9. Milestones and order of work

| # | Milestone | Done when |
|---|---|---|
| M0 | Discovery | `docs/mylearn-discovery.md` documents the player, media flow, video ID, and button anchor |
| M1 | Model bake-off | `models.toml` chosen; you approve 3 sample dubs |
| M2 | CLI pipeline | `colomboracle dub <file.mp4>` produces a synced Spanish track + `segments.json` |
| M3 | Companion server | axum API + progress over WebSocket + cache |
| M4 | Extension MVP | the button on mylearn dubs a real video and plays it in sync |
| M5 | cpui app | all six screens, Spider-Man theme, the extension's settings page matches |
| M6 | Quality pass | timing fit, English-span pronunciation, glossary UX, progressive playback |
| M7 | Packaging | MSI installer + first-run model setup |

**Quality targets:** ≥ 90% of segments fit their slot within 1.25× speed; drift < 80 ms; 100% of glossary terms kept; a 10-minute video dubbed in < 5 minutes on a 12 GB+ GPU.

---

## 10. What I need from you next

1. **Hardware:** GPU model and VRAM, RAM, and CPU.
2. **Login for Phase 0:** open mylearn.oracle.com in Chrome, log in, and open any course video. I'll inspect the player through Claude in Chrome (read-only).
3. ~~**Voice reference**~~ — resolved: Colombian female speaker from OpenSLR SLR72 (see §3.3).
4. **Confirm personal use**, which allows non-commercial model licenses like XTTS-v2 if one of them wins the bake-off.
