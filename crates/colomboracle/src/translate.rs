//! Translation English → neutral Latin American Spanish with the local model
//! (Gemma 3 12B or Qwen3 14B) running in `llama-server` (llama.cpp, Vulkan) on 127.0.0.1.
//!
//! The cues go in batches with the previous lines as context; the model must answer
//! with exactly one translation per line (a JSON schema enforces it), so timing is kept.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::companion::Cue;
use crate::engines;

pub const PORT: u16 = 47821;
const BATCH: usize = 16;
const CONTEXT: usize = 4;

/// A Spanish line with its slot in the video and the English it came from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EsCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub en: String,
}

const SYSTEM: &str = "Eres un traductor profesional de cursos técnicos de Oracle (nube, bases de datos, inteligencia artificial). \
Traduces del inglés al español latinoamericano neutro, para una narradora colombiana.\n\
Reglas:\n\
- Español neutro de Latinoamérica: «ustedes», «computadora», «revisar». Sin regionalismos («checar», «ahorita», «chévere») ni voseo.\n\
- Tono cercano e instructivo, como una profesora que explica. Siempre se dirige a los estudiantes en plural («ustedes»: «compárenlo», «pueden»), nunca en singular («usted» o «tú»).\n\
- Deja en inglés los nombres de productos y servicios (Oracle Cloud Infrastructure, OCI, Autonomous Database, OCI Generative AI, Oracle Database 23ai…), \
el código, los comandos, los nombres de API y las siglas (AI, LLM, RAG, API, SQL). Términos de uso común en español técnico también quedan en inglés: prompt, embeddings, chatbot, framework.\n\
- Lo demás se traduce de forma natural: «AI agent» → «agente de IA», «large language model» → «modelo de lenguaje grande».\n\
- Cada línea se va a narrar en el mismo tiempo que la original: sé conciso, no agregues nada, no expliques.\n\
- Una línea puede ser parte de una frase que sigue en la siguiente: tradúcela como fragmento que encaje con su vecina.\n\
- Responde solo con el JSON pedido: exactamente una traducción por línea, en el mismo orden.";

pub struct LlamaServer {
    child: tokio::process::Child,
    pub model_id: &'static str,
}

impl LlamaServer {
    /// Start `llama-server` with the model fully on the GPU and wait until it's loaded.
    pub async fn start(exe: &Path, model_id: &'static str, model: &Path, http: &reqwest::Client) -> Result<Self, String> {
        let mut c = engines::command(exe);
        if let Some(d) = exe.parent() {
            c.current_dir(d);
        }
        c.arg("-m").arg(model);
        c.args(["-ngl", "99", "-c", "8192", "--host", "127.0.0.1", "--port", &PORT.to_string(), "-np", "1"]);
        c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let child = c.spawn().map_err(|e| format!("no se pudo abrir llama-server: {e}"))?;
        engines::tie_to_app(&child);
        let mut s = LlamaServer { child, model_id };
        let t0 = Instant::now();
        loop {
            if let Ok(Some(st)) = s.child.try_wait() {
                return Err(format!("llama-server se cerró al cargar el modelo ({st}). ¿Hay memoria de video libre?"));
            }
            if let Ok(r) = http.get(format!("http://127.0.0.1:{PORT}/health")).timeout(Duration::from_secs(5)).send().await {
                if r.status().is_success() {
                    return Ok(s);
                }
            }
            if t0.elapsed() > Duration::from_secs(300) {
                let _ = s.child.kill().await;
                return Err("el modelo de traducción no terminó de cargar en 5 minutos".into());
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }
}

fn user_prompt(lines: &[&str], before: &[(String, String)]) -> String {
    let mut p = String::new();
    if !before.is_empty() {
        p.push_str("Contexto (ya traducido, no lo repitas):\n");
        for (en, es) in before {
            p.push_str(&format!("EN: {en}\nES: {es}\n"));
        }
        p.push('\n');
    }
    p.push_str(&format!("Traduce estas {} líneas:\n", lines.len()));
    for (i, l) in lines.iter().enumerate() {
        p.push_str(&format!("{}. {l}\n", i + 1));
    }
    p
}

/// Ask the server to translate `lines` (one answer per line, enforced by a JSON schema).
pub async fn translate_lines(http: &reqwest::Client, base_url: &str, lines: &[&str], before: &[(String, String)]) -> Result<Vec<String>, String> {
    let n = lines.len();
    let body = serde_json::json!({
        "messages": [
            {"role": "system", "content": SYSTEM},
            {"role": "user", "content": user_prompt(lines, before)},
        ],
        "temperature": 0.2,
        "max_tokens": 200 + 120 * n,
        "response_format": {
            "type": "json_object",
            "schema": {
                "type": "object",
                "properties": {"t": {"type": "array", "items": {"type": "string"}, "minItems": n, "maxItems": n}},
                "required": ["t"]
            }
        }
    });
    let r = http
        .post(format!("{base_url}/v1/chat/completions"))
        .timeout(Duration::from_secs(600))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("el modelo no respondió: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("el modelo respondió {}", r.status()));
    }
    let v: serde_json::Value = serde_json::from_str(&r.text().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let content = v["choices"][0]["message"]["content"].as_str().ok_or("respuesta sin contenido")?;
    let parsed: serde_json::Value = serde_json::from_str(content.trim()).map_err(|e| format!("el modelo no devolvió JSON: {e}"))?;
    let out: Vec<String> = parsed["t"]
        .as_array()
        .ok_or("falta la lista «t»")?
        .iter()
        .map(|x| x.as_str().unwrap_or("").trim().to_string())
        .collect();
    if out.len() != n || out.iter().any(String::is_empty) {
        return Err(format!("el modelo devolvió {} de {n} líneas", out.len()));
    }
    Ok(out)
}

/// Translate all cues. `progress(done, total)` after each batch.
pub async fn translate_cues(
    http: &reqwest::Client,
    base_url: &str,
    cues: &[Cue],
    mut progress: impl FnMut(usize, usize),
) -> Result<Vec<EsCue>, String> {
    let mut out: Vec<EsCue> = Vec::with_capacity(cues.len());
    for chunk in cues.chunks(BATCH) {
        let before: Vec<(String, String)> = out.iter().rev().take(CONTEXT).rev().map(|c| (c.en.clone(), c.text.clone())).collect();
        let lines: Vec<&str> = chunk.iter().map(|c| c.text.as_str()).collect();
        let mut tr = None;
        let mut last = String::new();
        for _ in 0..3 {
            match translate_lines(http, base_url, &lines, &before).await {
                Ok(t) => {
                    tr = Some(t);
                    break;
                }
                Err(e) => last = e,
            }
        }
        // A batch that keeps failing goes line by line.
        let tr = match tr {
            Some(t) => t,
            None => {
                let mut v = Vec::new();
                for l in &lines {
                    v.push(translate_lines(http, base_url, &[l], &before).await.map_err(|e| format!("{e} (antes: {last})"))?.remove(0));
                }
                v
            }
        };
        for (c, es) in chunk.iter().zip(tr) {
            out.push(EsCue { start: c.start, end: c.end, text: es, en: c.text.clone() });
        }
        progress(out.len(), cues.len());
    }
    Ok(out)
}

/// WebVTT of the Spanish script (handy to check it, or to show as subtitles).
pub fn to_vtt(cues: &[EsCue]) -> String {
    fn ts(s: f64) -> String {
        let ms = (s * 1000.0).round() as u64;
        format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    }
    let mut v = String::from("WEBVTT\n\n");
    for (i, c) in cues.iter().enumerate() {
        v.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, ts(c.start), ts(c.end), c.text));
    }
    v
}

/// Where a video's Spanish script is saved, by where it came from.
pub fn script_path(dir: &Path, from_mylearn: bool) -> PathBuf {
    dir.join(if from_mylearn { "segments_es_mylearn.json" } else { "segments_es_ia.json" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};

    /// A fake llama-server: "translates" by prefixing "ES:"; the first call fails.
    async fn fake_llama() -> String {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(b): Json<serde_json::Value>| {
                let calls = calls.clone();
                async move {
                    let n = b["response_format"]["schema"]["properties"]["t"]["maxItems"].as_u64().unwrap() as usize;
                    let prompt = b["messages"][1]["content"].as_str().unwrap().to_string();
                    let lines: Vec<String> = prompt
                        .lines()
                        .skip_while(|l| !l.starts_with("Traduce"))
                        .skip(1)
                        .filter_map(|l| l.split_once(". ").map(|(_, t)| format!("ES:{t}")))
                        .collect();
                    assert_eq!(lines.len(), n);
                    let content = if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        "no es json".to_string()
                    } else {
                        serde_json::json!({ "t": lines }).to_string()
                    };
                    Json(serde_json::json!({"choices": [{"message": {"content": content}}]}))
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{a}")
    }

    #[tokio::test]
    async fn translates_every_line_keeping_timing() {
        let base = fake_llama().await;
        let cues: Vec<Cue> = (0..37).map(|i| Cue { start: i as f64, end: i as f64 + 0.9, text: format!("line {i}") }).collect();
        let mut seen = 0;
        let es = translate_cues(&reqwest::Client::new(), &base, &cues, |d, _| seen = d).await.unwrap();
        assert_eq!(seen, 37);
        assert_eq!(es.len(), 37);
        assert_eq!(es[20], EsCue { start: 20.0, end: 20.9, text: "ES:line 20".into(), en: "line 20".into() });
        assert!(to_vtt(&es).contains("00:00:20.000 --> 00:00:20.900\nES:line 20"));
    }

    #[test]
    fn prompt_has_context_and_numbered_lines() {
        let p = user_prompt(&["Hello", "World"], &[("Hi".into(), "Hola".into())]);
        assert!(p.contains("EN: Hi\nES: Hola"));
        assert!(p.contains("1. Hello\n2. World"));
    }
}
