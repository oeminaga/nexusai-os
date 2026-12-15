#!/usr/bin/env python3
"""Generate speech-to-text test fixtures from the REFERENCE implementation
(Hugging Face transformers' Whisper), never from our own code (2026-12-01).

Writes tests/fixtures/stt/:
  jfk.wav            16 kHz mono PCM16, the 11 s JFK clip from openai/whisper
  mel_filters.f32    80 x 201 Slaney mel filter bank (row-major, LE f32)
  mel_jfk_head.f32   first 200 frames of the 80 x 3000 log-mel (mel-major,
                     row stride 200)
  enc_jfk.f32        encoder output rows 0 and 99 (2 x 384)
  ids_jfk.txt        greedy token ids (no timestamps), one line
  text_jfk.txt       decoded text

Needs the optional .venv-ml (torch transformers soundfile).
  python3 tools/whisper_goldens.py --audio <jfk.flac> --model <hf dir>
"""
import argparse
import pathlib

import numpy as np
import soundfile as sf
import torch
from transformers import WhisperFeatureExtractor, WhisperForConditionalGeneration, WhisperTokenizer

OUT = pathlib.Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "stt"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--audio", required=True)
    ap.add_argument("--model", required=True)
    a = ap.parse_args()
    OUT.mkdir(parents=True, exist_ok=True)

    audio, sr = sf.read(a.audio, dtype="float32")
    if audio.ndim == 2:
        audio = audio.mean(axis=1)
    if sr != 16000:
        import librosa
        audio = librosa.resample(audio, orig_sr=sr, target_sr=16000)
    audio = np.clip(np.round(audio * 32767.0), -32768, 32767).astype(np.int16)
    sf.write(OUT / "jfk.wav", audio, 16000, subtype="PCM_16")
    x = audio.astype(np.float32) / 32768.0

    fe = WhisperFeatureExtractor.from_pretrained(a.model)
    np.ascontiguousarray(fe.mel_filters.T, dtype="<f4").tofile(OUT / "mel_filters.f32")
    mel = fe(x, sampling_rate=16000, return_tensors="np").input_features[0]  # 80 x 3000
    np.ascontiguousarray(mel[:, :200], dtype="<f4").tofile(OUT / "mel_jfk_head.f32")

    model = WhisperForConditionalGeneration.from_pretrained(a.model).eval()
    tok = WhisperTokenizer.from_pretrained(a.model)
    with torch.no_grad():
        feats = torch.from_numpy(mel[None])
        enc = model.model.encoder(feats).last_hidden_state[0].numpy()
        np.ascontiguousarray(enc[[0, 99]], dtype="<f4").tofile(OUT / "enc_jfk.f32")
        # Plain greedy loop (no HF generation logits processors) so the
        # kernel's decoder has one unambiguous reference.
        sot = tok.convert_tokens_to_ids("<|startoftranscript|>")
        nots = tok.convert_tokens_to_ids("<|notimestamps|>")
        eot = tok.eos_token_id
        ids = [sot, nots]
        for _ in range(224):
            logits = model(encoder_outputs=(torch.from_numpy(enc[None]),),
                           decoder_input_ids=torch.tensor([ids])).logits[0, -1]
            logits[nots + 1:] = -float("inf")  # suppress timestamp tokens
            nxt = int(logits.argmax())
            if nxt == eot:
                break
            ids.append(nxt)
    out_ids = ids[2:]
    (OUT / "ids_jfk.txt").write_text(" ".join(map(str, out_ids)) + "\n")
    text = tok.decode(out_ids, skip_special_tokens=True)
    (OUT / "text_jfk.txt").write_text(text + "\n")
    print(f"sot={sot} nots={nots} eot={eot} tokens={len(out_ids)}")
    print(text)


if __name__ == "__main__":
    main()
