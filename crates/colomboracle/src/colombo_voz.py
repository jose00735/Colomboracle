"""Colomboracle voice worker: XTTS-v2 (Coqui) on the CPU, cloning the narrator.

Started by the app with:  python -u colombo_voz.py --model <xtts dir> --ref <clip.wav> [--threads N]
Protocol (one JSON object per line):
  app -> worker  {"text": "...", "out": "C:/.../seg.wav", "speed": 1.0}
  worker -> app  {"ready": true}                 once the model is loaded
                 {"ok": true, "seconds": 3.2}     per request
                 {"ok": false, "error": "..."}
Only these JSON lines go to stdout; everything the libraries print goes to stderr.
"""

import argparse
import json
import os
import sys
import wave

REPLY = sys.stdout
sys.stdout = sys.stderr  # keep library chatter off the protocol channel


def reply(obj):
    REPLY.write(json.dumps(obj, ensure_ascii=False) + "\n")
    REPLY.flush()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", required=True)
    ap.add_argument("--ref", required=True, action="append")
    ap.add_argument("--threads", type=int, default=0)
    ap.add_argument("--lang", default="es")
    a = ap.parse_args()

    try:
        import numpy as np
        import torch
        from TTS.tts.configs.xtts_config import XttsConfig
        from TTS.tts.models.xtts import Xtts

        if a.threads > 0:
            torch.set_num_threads(a.threads)
        cfg = XttsConfig()
        cfg.load_json(os.path.join(a.model, "config.json"))
        model = Xtts.init_from_config(cfg)
        model.load_checkpoint(cfg, checkpoint_dir=a.model, use_deepspeed=False)
        model.eval()
        latent, embedding = model.get_conditioning_latents(audio_path=a.ref)
        rate = cfg.audio.output_sample_rate if hasattr(cfg, "audio") else 24000
    except Exception as e:  # noqa: BLE001 - report anything to the app
        reply({"ready": False, "error": f"{type(e).__name__}: {e}"})
        return 1
    reply({"ready": True, "rate": rate})

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            with torch.inference_mode():
                out = model.inference(
                    req["text"],
                    a.lang,
                    latent,
                    embedding,
                    temperature=0.65,
                    speed=float(req.get("speed", 1.0)),
                    enable_text_splitting=False,  # the app sends whole sentences
                )
            w = out["wav"]
            w = w.detach().cpu().numpy() if hasattr(w, "detach") else np.asarray(w)
            pcm = (np.clip(w, -1.0, 1.0) * 32767).astype("<i2")
            tmp = req["out"] + ".part"
            with wave.open(tmp, "wb") as f:
                f.setnchannels(1)
                f.setsampwidth(2)
                f.setframerate(rate)
                f.writeframes(pcm.tobytes())
            os.replace(tmp, req["out"])
            reply({"ok": True, "seconds": len(pcm) / rate})
        except Exception as e:  # noqa: BLE001
            reply({"ok": False, "error": f"{type(e).__name__}: {e}"})
    return 0


if __name__ == "__main__":
    sys.exit(main())
