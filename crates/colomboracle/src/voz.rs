//! The voice stage: the Spanish script read aloud by XTTS-v2 (Coqui), cloning the
//! Colombian narrator (OpenSLR 72), on the CPU so the Radeon stays free for translation.
//!
//! - The model (`xtts-v2`) is a catalog model like the others (download or import).
//! - XTTS runs in Python: the app makes its own environment in `<models>/voz-python`
//!   (a venv that reuses the PyTorch already installed on the PC) and installs Coqui TTS
//!   there once, then keeps `colombo_voz.py` loaded while there is work.
//! - Short caption lines are joined into sentences (better intonation), each sentence is
//!   spoken and fitted into its time: faster speech if it runs long, then a slight tempo
//!   change, and only then a small push past its start. The result is one WAV for the
//!   whole video, which `Companion::finish_with_wav` turns into the library MP3.
//! - Spoken sentences are kept in `<cache>/<video>/voz/`, so an interrupted video
//!   continues where it stopped.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use colombo_models::Store;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};

pub const XTTS: &str = "xtts-v2";
const SCRIPT: &str = include_str!("colombo_voz.py");
const NARRADORA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/narradora.wav"));
/// Coqui TTS versions known to load XTTS-v2 with PyTorch 2.x on Windows.
const COQUI: &str = "coqui-tts>=0.25,<0.28";
/// XTTS still imports helpers that transformers 5 removed.
const TRANSFORMERS: &str = "transformers>=4.57,<5";
/// Used when the PC has no PyTorch yet (CPU build).
const TORCH_FALLBACK: &str = "2.6.0";

/// The XTTS-v2 folder, when all its files are installed.
pub fn model_dir(root: &Path) -> Option<PathBuf> {
    let store = Store::open(root).ok()?;
    let m = store.get_installed(XTTS).ok()??;
    let ok = m.files.iter().all(|f| std::fs::metadata(store.final_path(XTTS, &f.name)).is_ok_and(|x| x.len() == f.size));
    (ok && !m.files.is_empty()).then(|| store.model_dir(XTTS))
}

pub fn env_dir(root: &Path) -> PathBuf {
    root.join("voz-python")
}

fn env_python(root: &Path) -> PathBuf {
    env_dir(root).join("Scripts").join("python.exe")
}

/// The voice's Python environment is ready (made and checked once).
pub fn env_ready(root: &Path) -> bool {
    env_python(root).is_file() && env_dir(root).join(".listo").is_file()
}

/// What's missing for the voice, in words for the user (the Python environment is made
/// by the app itself, so it isn't listed).
pub fn missing_for_voice(root: &Path) -> Vec<&'static str> {
    let mut v = Vec::new();
    if crate::tools::ffmpeg(root).is_none() {
        v.push("ffmpeg");
    }
    if model_dir(root).is_none() {
        v.push("«Voz XTTS-v2»");
    }
    v
}

async fn run(exe: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = crate::engines::command(exe);
    c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = c.output().await.map_err(|e| format!("{}: {e}", exe.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let last: Vec<&str> = err.lines().rev().filter(|l| !l.trim().is_empty()).take(3).collect();
        Err(last.into_iter().rev().collect::<Vec<_>>().join(" · "))
    }
}

/// A Python 3.10–3.12 on this PC: (exe, "3.11").
async fn base_python() -> Option<(PathBuf, String)> {
    const PROBE: &str = "import sys;print(sys.executable);print('%d.%d'%sys.version_info[:2])";
    let mut tries: Vec<(PathBuf, Vec<&str>)> = ["-3.11", "-3.12", "-3.10"].iter().map(|v| (PathBuf::from("py"), vec![*v, "-c", PROBE])).collect();
    tries.push((PathBuf::from("python"), vec!["-c", PROBE]));
    for (exe, args) in tries {
        if let Ok(out) = run(&exe, &args).await {
            let mut l = out.lines();
            if let (Some(p), Some(v)) = (l.next(), l.next()) {
                if ["3.10", "3.11", "3.12"].contains(&v.trim()) {
                    return Some((PathBuf::from(p.trim()), v.trim().to_string()));
                }
            }
        }
    }
    None
}

/// Make `<models>/voz-python` and install Coqui TTS in it (needs internet, once).
/// `say` reports what's happening, for the activity log.
pub async fn setup_env(root: &Path, say: impl Fn(String)) -> Result<(), String> {
    let env = env_dir(root);
    let py = env_python(root);
    if !py.is_file() {
        let (base, ver) = base_python().await.ok_or(
            "no encontré Python 3.10, 3.11 o 3.12 en este PC (instálalo desde python.org y vuelve a intentar)".to_string(),
        )?;
        say(format!("Preparando el entorno de la voz con Python {ver} ({})…", base.display()));
        let _ = std::fs::remove_dir_all(&env);
        let env_s = env.to_string_lossy().to_string();
        run(&base, &["-m", "venv", "--system-site-packages", &env_s]).await.map_err(|e| format!("no pude crear el entorno: {e}"))?;
    }
    // Reuse the PC's PyTorch (no 200 MB download) and pin it so pip doesn't replace it.
    let torch = run(&py, &["-c", "import torch;print(torch.__version__.split('+')[0])"]).await.ok();
    let v = torch.clone().unwrap_or_else(|| TORCH_FALLBACK.into());
    say(match &torch {
        Some(t) => format!("Instalando Coqui TTS (usa el PyTorch {t} que ya tienes). Descarga de unos 100–300 MB…"),
        None => format!("Instalando PyTorch {v} (CPU) y Coqui TTS. Descarga de unos 400–600 MB…"),
    });
    let pins = env.join("constraints.txt");
    // transformers 5 dropped `pytorch_utils.isin_mps_friendly`, which XTTS imports;
    // coqui-tts only asks for >=4.57, so cap it here.
    std::fs::write(&pins, format!("torch=={v}\ntorchaudio=={v}\n{TRANSFORMERS}\n")).map_err(|e| e.to_string())?;
    let pins_s = pins.to_string_lossy().to_string();
    let torch_req = format!("torch=={v}");
    let audio_req = format!("torchaudio=={v}");
    let mut args = vec!["-m", "pip", "install", "--disable-pip-version-check", "--no-input", "--prefer-binary", "-c", &pins_s, COQUI, TRANSFORMERS, &audio_req];
    if torch.is_none() {
        args.push(&torch_req);
    }
    run(&py, &args).await.map_err(|e| format!("pip no pudo instalar Coqui TTS: {e}"))?;
    run(&py, &["-c", "from TTS.tts.models.xtts import Xtts"]).await.map_err(|e| format!("Coqui TTS quedó instalado pero no carga: {e}"))?;
    std::fs::write(env.join(".listo"), b"ok").map_err(|e| e.to_string())?;
    say("Entorno de la voz listo.".into());
    Ok(())
}

/// Write the worker script and the narrator's clip next to the environment.
fn materialize(root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let env = env_dir(root);
    std::fs::create_dir_all(&env).map_err(|e| e.to_string())?;
    let script = env.join("colombo_voz.py");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
        std::fs::write(&script, SCRIPT).map_err(|e| e.to_string())?;
    }
    if NARRADORA.is_empty() {
        return Err("esta compilación no trae la voz de referencia (voices/narradora_co_a.wav)".into());
    }
    let clip = env.join("narradora.wav");
    if std::fs::metadata(&clip).map(|m| m.len()).ok() != Some(NARRADORA.len() as u64) {
        std::fs::write(&clip, NARRADORA).map_err(|e| e.to_string())?;
    }
    Ok((script, clip))
}

/// The XTTS worker, loaded and waiting for sentences.
pub struct Voz {
    child: Child,
    stdin: ChildStdin,
    out: Lines<BufReader<ChildStdout>>,
    pub rate: u32,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    ready: Option<bool>,
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    rate: Option<u32>,
    #[serde(default)]
    error: Option<String>,
}

impl Voz {
    /// Start the worker for the installed model (`python` and `script` may be overridden in tests).
    pub async fn start(root: &Path) -> Result<Self, String> {
        let model = model_dir(root).ok_or("la voz XTTS-v2 no está instalada")?;
        let (script, clip) = materialize(root)?;
        Self::spawn(&env_python(root), &script, &model, &clip, &env_dir(root).join("voz.log")).await
    }

    pub async fn spawn(python: &Path, script: &Path, model: &Path, clip: &Path, log: &Path) -> Result<Self, String> {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8).min(16).to_string();
        let mut c = crate::engines::command(python);
        c.arg("-u")
            .arg(script)
            .arg("--model")
            .arg(model)
            .arg("--ref")
            .arg(clip)
            .args(["--threads", &threads])
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(log).map(Stdio::from).unwrap_or_else(|_| Stdio::null()));
        let mut child = c.spawn().map_err(|e| format!("no pude iniciar Python: {e}"))?;
        crate::engines::tie_to_app(&child);
        let stdin = child.stdin.take().ok_or("sin stdin")?;
        let out = BufReader::new(child.stdout.take().ok_or("sin stdout")?).lines();
        let mut me = Voz { child, stdin, out, rate: 24000 };
        let r = tokio::time::timeout(Duration::from_secs(900), me.reply())
            .await
            .map_err(|_| "la voz tardó más de 15 minutos en cargar".to_string())??;
        if r.ready != Some(true) {
            return Err(format!("la voz no cargó: {} (detalles en {})", r.error.unwrap_or_default(), log.display()));
        }
        me.rate = r.rate.unwrap_or(24000);
        Ok(me)
    }

    async fn reply(&mut self) -> Result<Reply, String> {
        loop {
            let line = self.out.next_line().await.map_err(|e| e.to_string())?.ok_or("el proceso de la voz se cerró")?;
            if let Ok(r) = serde_json::from_str::<Reply>(line.trim()) {
                return Ok(r);
            }
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Speak `text` into `out` (WAV); returns its length in seconds.
    pub async fn say(&mut self, text: &str, speed: f32, out: &Path) -> Result<f64, String> {
        let req = serde_json::json!({ "text": text, "out": out.to_string_lossy(), "speed": speed });
        self.stdin.write_all(format!("{req}\n").as_bytes()).await.map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())?;
        let r = tokio::time::timeout(Duration::from_secs(600), self.reply()).await.map_err(|_| "una frase tardó más de 10 minutos".to_string())??;
        if r.ok != Some(true) {
            return Err(r.error.unwrap_or_else(|| "la voz no respondió bien".into()));
        }
        Ok(wav_seconds(out).unwrap_or(0.0))
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }
}

// ---------- the script → sentences ----------

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sentence {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

fn clean(t: &str) -> String {
    let mut s = String::new();
    let mut depth = 0;
    for ch in t.chars() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            '\n' | '\r' | '\t' => s.push(' '),
            _ => s.push(ch),
        }
    }
    let s = s.trim_start_matches(['-', '–', '—', ' ']).to_string();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Join caption lines into sentences: until a full stop, a pause of over a second,
/// 12 seconds or ~220 characters.
pub fn sentences(cues: &[ScriptCue]) -> Vec<Sentence> {
    let mut out: Vec<Sentence> = Vec::new();
    let mut cur: Option<Sentence> = None;
    for c in cues {
        let t = clean(&c.text);
        if t.is_empty() {
            continue;
        }
        if let Some(s) = cur.as_mut() {
            let gap = c.start - s.end;
            let ended = s.text.ends_with(['.', '?', '!', '…', ':', ';']);
            if ended || gap > 1.0 || c.end - s.start > 12.0 || s.text.chars().count() + t.chars().count() > 220 {
                out.push(cur.take().unwrap());
            }
        }
        match cur.as_mut() {
            Some(s) => {
                s.text.push(' ');
                s.text.push_str(&t);
                s.end = c.end;
            }
            None => cur = Some(Sentence { start: c.start, end: c.end, text: t }),
        }
    }
    out.extend(cur);
    out
}

// ---------- WAV helpers (16-bit mono PCM) ----------

/// (sample rate, samples) of a 16-bit mono WAV.
pub fn read_wav(p: &Path) -> Option<(u32, Vec<i16>)> {
    let b = std::fs::read(p).ok()?;
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let (mut i, mut rate) = (12, 0u32);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        let body = &b[i + 8..(i + 8 + len).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            rate = u32::from_le_bytes(body[4..8].try_into().ok()?);
        } else if id == b"data" {
            let s = body.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            return (rate > 0).then_some((rate, s));
        }
        i += 8 + len + (len & 1);
    }
    None
}

pub fn write_wav(p: &Path, rate: u32, s: &[i16]) -> std::io::Result<()> {
    let data = (s.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for x in s {
        b.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(p, b)
}

fn wav_seconds(p: &Path) -> Option<f64> {
    read_wav(p).map(|(r, s)| s.len() as f64 / r as f64)
}

/// Trim leading/trailing near-silence (XTTS adds some), keeping a few milliseconds.
fn trim(rate: u32, s: &[i16]) -> &[i16] {
    let loud = |x: &i16| x.unsigned_abs() > 400;
    let pad = (rate / 50) as usize; // 20 ms
    let a = s.iter().position(loud).unwrap_or(0).saturating_sub(pad);
    let b = s.iter().rposition(loud).map(|i| (i + pad).min(s.len())).unwrap_or(s.len());
    if a < b { &s[a..b] } else { s }
}

/// Slightly faster tempo, same pitch (ffmpeg atempo), in place.
async fn tempo(ffmpeg: &Path, wav: &Path, factor: f64) -> Result<(), String> {
    let tmp = wav.with_extension("tempo.wav");
    let f = format!("atempo={factor:.3}");
    let (i, o) = (wav.to_string_lossy().to_string(), tmp.to_string_lossy().to_string());
    run(ffmpeg, &["-y", "-v", "error", "-i", &i, "-filter:a", &f, "-ac", "1", "-c:a", "pcm_s16le", &o]).await?;
    std::fs::rename(&tmp, wav).map_err(|e| e.to_string())
}

/// Most speed-up allowed: XTTS's own speed, then tempo on top.
const MAX_SPEED: f64 = 1.25;
const MAX_TEMPO: f64 = 1.2;

/// Speak every sentence of the script and lay them on one timeline. `progress(done,
/// total)` after each sentence; returning false from `go_on` pauses (the spoken
/// sentences stay saved). Ok(None) = paused.
pub async fn dub(
    voz: &mut Voz,
    ffmpeg: &Path,
    script: &[ScriptCue],
    work: &Path,
    out_wav: &Path,
    mut go_on: impl FnMut() -> bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<Option<()>, String> {
    let lines = sentences(script);
    if lines.is_empty() {
        return Err("el guion en español está vacío".into());
    }
    std::fs::create_dir_all(work).map_err(|e| e.to_string())?;
    let rate = voz.rate;
    let total_secs = lines.last().map(|l| l.end).unwrap_or(0.0) + 2.0;
    let mut track: Vec<i16> = vec![0; (total_secs * rate as f64) as usize];
    let mut cursor = 0.0f64;
    for (i, l) in lines.iter().enumerate() {
        if !go_on() {
            return Ok(None);
        }
        let wav = work.join(format!("{i:04}.wav"));
        let note = work.join(format!("{i:04}.txt"));
        let at = l.start.max(cursor);
        let next = lines.get(i + 1).map(|n| n.start).unwrap_or(l.end + 1.5);
        let room = (next - at).max(0.6);
        // Reuse a sentence already spoken for this exact text.
        let cached = std::fs::read_to_string(&note).ok().as_deref() == Some(l.text.as_str()) && wav.is_file();
        if !cached {
            let mut d = voz.say(&l.text, 1.0, &wav).await?;
            if d > room * 1.03 {
                let speed = (d / room).min(MAX_SPEED);
                d = voz.say(&l.text, speed as f32, &wav).await?;
            }
            if d > room * 1.05 {
                tempo(ffmpeg, &wav, (d / room).min(MAX_TEMPO)).await?;
            }
            std::fs::write(&note, &l.text).map_err(|e| e.to_string())?;
        }
        let (r, samples) = read_wav(&wav).ok_or("no pude leer una frase generada")?;
        if r != rate {
            return Err(format!("la frase salió a {r} Hz y no a {rate} Hz"));
        }
        let clip = trim(r, &samples);
        let from = (at * rate as f64) as usize;
        if track.len() < from + clip.len() {
            track.resize(from + clip.len(), 0);
        }
        for (k, x) in clip.iter().enumerate() {
            track[from + k] = track[from + k].saturating_add(*x);
        }
        cursor = at + clip.len() as f64 / rate as f64 + 0.08;
        progress(i + 1, lines.len());
    }
    write_wav(out_wav, rate, &track).map_err(|e| format!("no pude guardar el audio: {e}"))?;
    Ok(Some(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: f64, end: f64, text: &str) -> ScriptCue {
        ScriptCue { start, end, text: text.into() }
    }

    #[test]
    fn captions_become_sentences() {
        let s = sentences(&[
            cue(0.0, 2.0, "En esta lección, veamos"),
            cue(2.0, 4.0, "qué es un agente\nde IA."),
            cue(4.2, 6.0, "[Música]"),
            cue(6.0, 8.0, "- Comencemos."),
            cue(10.0, 11.0, "Sin punto"),
            cue(11.2, 12.0, "y sigue"),
        ]);
        assert_eq!(
            s,
            vec![
                Sentence { start: 0.0, end: 4.0, text: "En esta lección, veamos qué es un agente de IA.".into() },
                Sentence { start: 6.0, end: 8.0, text: "Comencemos.".into() },
                Sentence { start: 10.0, end: 12.0, text: "Sin punto y sigue".into() },
            ]
        );
    }

    #[test]
    fn wav_round_trip_and_trim() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.wav");
        let mut s = vec![0i16; 2400];
        s.extend(std::iter::repeat(5000).take(1000));
        s.extend(vec![0i16; 2400]);
        write_wav(&p, 24000, &s).unwrap();
        let (r, back) = read_wav(&p).unwrap();
        assert_eq!((r, back.len()), (24000, s.len()));
        let t = trim(r, &back);
        assert!(t.len() >= 1000 && t.len() <= 1000 + 2 * 480 + 2, "{}", t.len());
    }

    /// The whole voice stage with a fake XTTS (a Python script that writes beeps).
    #[tokio::test]
    async fn dub_with_fake_worker() {
        let Some(ff) = crate::tools::ffmpeg(Path::new("E:/IA/Colomboracle")).or_else(|| colombo_audio::ffmpeg::locate(&[])) else {
            eprintln!("sin ffmpeg: se omite");
            return;
        };
        let Some((py, _)) = base_python().await else {
            eprintln!("sin Python: se omite");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.py");
        std::fs::write(
            &fake,
            r#"
import json, sys, wave, struct
print(json.dumps({"ready": True, "rate": 24000}), flush=True)
for line in sys.stdin:
    r = json.loads(line)
    n = int(24000 * 0.12 * len(r["text"].split()) / float(r["speed"]))
    with wave.open(r["out"], "wb") as f:
        f.setnchannels(1); f.setsampwidth(2); f.setframerate(24000)
        f.writeframes(struct.pack("<%dh" % n, *([3000, -3000] * (n // 2) + [0] * (n % 2))))
    print(json.dumps({"ok": True}), flush=True)
"#,
        )
        .unwrap();
        let mut voz = Voz::spawn(&py, &fake, dir.path(), dir.path(), &dir.path().join("log.txt")).await.unwrap();
        let script = vec![
            cue(0.0, 1.0, "Hola a todos."),
            // 30 words at 0.12 s = 3.6 s into ~2 s: needs speed, tempo and a push.
            cue(1.2, 3.0, &"palabra ".repeat(30)),
            cue(3.2, 5.0, "Fin."),
        ];
        let out = dir.path().join("dub.wav");
        let mut seen = 0;
        let r = dub(&mut voz, &ff, &script, &dir.path().join("voz"), &out, || true, |d, _| seen = d).await.unwrap();
        assert!(r.is_some());
        assert_eq!(seen, 3);
        let (rate, s) = read_wav(&out).unwrap();
        let secs = s.len() as f64 / rate as f64;
        assert!(secs > 5.0 && secs < 8.0, "{secs}");
        assert!(s[(1.25 * 24000.0) as usize..(1.5 * 24000.0) as usize].iter().any(|x| *x != 0), "the long line starts on time");
        // A second run reuses what was spoken.
        let r = dub(&mut voz, &ff, &script, &dir.path().join("voz"), &out, || true, |_, _| {}).await.unwrap();
        assert!(r.is_some());
        voz.stop().await;
    }
}
