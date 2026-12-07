//! Transcription with Whisper for videos without English captions:
//! ffmpeg pulls only the audio rendition from MyLearn's HLS stream (16 kHz mono WAV),
//! then `whisper-cli` (whisper.cpp, CPU) turns it into timed English segments.

use std::path::Path;
use std::time::Duration;

use crate::companion::Cue;
use crate::engines;

/// Audio of a video as 16 kHz mono WAV (what Whisper wants). `src` is the HLS master
/// (preferred: the audio track alone, a few MB) or the progressive MP4.
pub async fn extract_audio(ffmpeg: &Path, src: &str, out: &Path) -> Result<(), String> {
    let tmp = out.with_extension("part.wav");
    let mut c = engines::command(ffmpeg);
    c.args(["-nostdin", "-y", "-loglevel", "error", "-i", src, "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&tmp)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let child = c.spawn().map_err(|e| format!("no se pudo abrir ffmpeg: {e}"))?;
    engines::tie_to_app(&child);
    let out_ = tokio::time::timeout(Duration::from_secs(30 * 60), child.wait_with_output())
        .await
        .map_err(|_| "ffmpeg tardó más de 30 minutos bajando el audio".to_string())?
        .map_err(|e| e.to_string())?;
    if !out_.status.success() {
        let _ = std::fs::remove_file(&tmp);
        let err = String::from_utf8_lossy(&out_.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("sin detalle");
        return Err(format!("ffmpeg no pudo bajar el audio: {last}"));
    }
    std::fs::rename(&tmp, out).map_err(|e| e.to_string())
}

/// Run whisper.cpp on a 16 kHz WAV; English, timestamps per segment.
pub async fn transcribe(cli: &Path, model: &Path, wav: &Path, work_dir: &Path) -> Result<Vec<Cue>, String> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8).clamp(4, 16);
    let base = work_dir.join("whisper");
    let json = base.with_extension("json");
    let _ = std::fs::remove_file(&json);
    let mut c = engines::command(cli);
    // The DLLs ship next to the exe.
    if let Some(d) = cli.parent() {
        c.current_dir(d);
    }
    c.arg("-m").arg(model).arg("-f").arg(wav);
    c.args(["-l", "en", "-t", &threads.to_string(), "-oj", "-np", "-of"]).arg(&base);
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    let child = c.spawn().map_err(|e| format!("no se pudo abrir whisper.cpp: {e}"))?;
    engines::tie_to_app(&child);
    let out = tokio::time::timeout(Duration::from_secs(3 * 60 * 60), child.wait_with_output())
        .await
        .map_err(|_| "Whisper tardó más de 3 horas".to_string())?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("sin detalle");
        return Err(format!("whisper.cpp falló: {last}"));
    }
    let raw = std::fs::read(&json).map_err(|e| format!("whisper.cpp no dejó su resultado: {e}"))?;
    parse_whisper_json(&raw)
}

/// `whisper-cli -oj` output → cues (seconds).
pub fn parse_whisper_json(raw: &[u8]) -> Result<Vec<Cue>, String> {
    let v: serde_json::Value = serde_json::from_slice(raw).map_err(|e| format!("resultado de Whisper ilegible: {e}"))?;
    let segs = v["transcription"].as_array().ok_or("el resultado de Whisper no trae «transcription»")?;
    let cues: Vec<Cue> = segs
        .iter()
        .filter_map(|s| {
            let text = s["text"].as_str()?.trim().to_string();
            let start = s["offsets"]["from"].as_f64()? / 1000.0;
            let end = s["offsets"]["to"].as_f64()? / 1000.0;
            // Whisper marks silence/music this way; nothing to translate.
            let noise = text.is_empty() || (text.starts_with('[') && text.ends_with(']')) || (text.starts_with('(') && text.ends_with(')'));
            (!noise && end > start).then_some(Cue { start, end, text })
        })
        .collect();
    if cues.is_empty() {
        return Err("Whisper no encontró habla en inglés en el audio.".into());
    }
    Ok(cues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_json_to_cues() {
        let raw = br#"{"result":{"language":"en"},"transcription":[
            {"timestamps":{"from":"00:00:00,000","to":"00:00:03,200"},"offsets":{"from":0,"to":3200},"text":" Welcome to this module."},
            {"timestamps":{"from":"00:00:03,200","to":"00:00:05,000"},"offsets":{"from":3200,"to":5000},"text":" [MUSIC]"},
            {"timestamps":{"from":"00:00:05,000","to":"00:00:09,500"},"offsets":{"from":5000,"to":9500},"text":" AI agents can plan and act."}]}"#;
        let c = parse_whisper_json(raw).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], Cue { start: 0.0, end: 3.2, text: "Welcome to this module.".into() });
        assert_eq!(c[1].start, 5.0);
        assert!(parse_whisper_json(br#"{"transcription":[]}"#).is_err());
    }
}
