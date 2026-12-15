//! One spoken turn for the GUI and other kernel callers (2026-12-02):
//! `say` (on-device voice to the jack) and `listen_turn` (microphone into
//! RAM until the speaker stops, then transcribe).  Used by NXUI's
//! `on=say:` / `on=listen:` actions; the Python `audio` module has its own
//! loop over the same drivers.  Audio never leaves RAM and every buffer is
//! zeroed before it is freed.

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::audio_out;
use crate::kernel::speech_endpoint::{rms, Endpointer, Turn};

/// Capture rate: the Orange Pi 5B's ES8388 runs a fixed 48 kHz clock.
pub const RATE: u32 = 48_000;
const FRAME_MS: u32 = 20;
const FRAME_BYTES: usize = (RATE / 1000 * FRAME_MS * 2) as usize; // mono 16-bit
/// Wait at most this long for speech to start.
const WAIT_S: u32 = 10;
/// Longest turn (Whisper's window).
const MAX_S: u32 = 30;
const PREROLL_MS: u32 = 300;
const MIN_SPEECH_MS: u32 = 200;

/// Speak `text` with the on-device voice, loading the voice pack on first
/// use.  Blocks until the audio is queued to the jack.
pub fn say(text: &str) -> Result<(), &'static str> {
    use crate::kernel::tts_engine;
    if text.is_empty() || text.len() > 4096 {
        return Err("say: text must be 1..4096 bytes");
    }
    if !tts_engine::is_loaded()
        && tts_engine::load_from_disk_blob(crate::arch::aarch64::counter_value()).is_err()
    {
        return Err("say: voice pack unavailable");
    }
    let mut sink = crate::kernel::jack_sink::JackSink::new();
    tts_engine::say(text.as_bytes(), &mut sink, None)
        .map(|_| ())
        .map_err(|_| "say: synthesis or playback failed")
}

/// Speak `text` on the live path (2026-12-13): synthesise now, queue the
/// audio and return while it is still playing, so the caller can go on
/// generating.  `Ok(false)` = live playback is not available on this board
/// or failed (the caller uses [`say`]); the voice model takes about three
/// seconds of speech per call, so pass short phrases
/// (`speech_endpoint::phrase_cut`).
pub fn say_live(text: &str) -> Result<bool, &'static str> {
    #[cfg(feature = "board-orangepi-5b")]
    {
        use crate::kernel::tts_engine;
        if text.is_empty() || text.len() > 4096 {
            return Err("say: text must be 1..4096 bytes");
        }
        if !tts_engine::is_loaded()
            && tts_engine::load_from_disk_blob(crate::arch::aarch64::counter_value()).is_err()
        {
            return Err("say: voice pack unavailable");
        }
        let mut sink = crate::kernel::jack_sink::LiveSink;
        match tts_engine::say(text.as_bytes(), &mut sink, None) {
            Ok(_) => Ok(true),
            Err(crate::kernel::tts_infer::TtsError::SinkUnavailable) => Ok(false),
            Err(_) => Err("say: synthesis failed"),
        }
    }
    #[cfg(not(feature = "board-orangepi-5b"))]
    {
        let _ = text;
        Ok(false)
    }
}

/// True while speech queued by [`say_live`] is still being played.  The
/// non-blocking question behind Python `await voice.aio.wait()`.
#[must_use]
pub fn live_speaking() -> bool {
    #[cfg(feature = "board-orangepi-5b")]
    {
        use crate::drivers::audio_es8388 as codec;
        codec::live_active() && codec::live_queued() > 0
    }
    #[cfg(not(feature = "board-orangepi-5b"))]
    {
        false
    }
}

/// Wait until everything queued by [`say_live`] has been heard (bounded:
/// the queue length plus two seconds), then stop the live stream so the
/// microphone can be opened.  Ctrl-C drops what is left.
pub fn live_finish() {
    #[cfg(feature = "board-orangepi-5b")]
    {
        use crate::drivers::audio_es8388 as codec;
        if !codec::live_active() {
            return;
        }
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let start = crate::arch::aarch64::counter_value();
        let budget = freq * (codec::live_queued() as u64 / u64::from(RATE) + 2);
        while codec::live_queued() > 0 {
            if crate::arch::aarch64::counter_value().wrapping_sub(start) > budget
                || crate::kernel::busy_cancel_latch::BUSY_CANCEL.take()
            {
                break;
            }
            crate::kernel::fault::pet_tick();
            core::hint::spin_loop();
        }
        // The FIFO still holds under a millisecond; let it out.
        let tail = crate::arch::aarch64::counter_value();
        while crate::arch::aarch64::counter_value().wrapping_sub(tail) < freq / 200 {
            core::hint::spin_loop();
        }
        codec::live_stop();
    }
}

/// The voice of one streamed answer (2026-12-13): live (queued) playback
/// while it works, the blocking path after that, silent once the voice has
/// failed - the text reaches the caller either way.
pub struct PhraseVoice {
    live: bool,
    ok: bool,
    /// Why the voice stopped, when it did.
    pub err: Option<&'static str>,
}

impl PhraseVoice {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            live: true,
            ok: true,
            err: None,
        }
    }

    /// Speak one piece of text (a phrase from `speech_endpoint::phrase_cut`).
    pub fn speak(&mut self, piece: &[u8]) {
        let Ok(text) = core::str::from_utf8(piece) else {
            return;
        };
        let text = text.trim();
        if !self.ok || !text.bytes().any(|b| b.is_ascii_alphanumeric() || b >= 0x80) {
            return;
        }
        if let Err(why) = self.speak_once(text) {
            // Too long for one synthesis call (about three seconds of
            // speech): say it as two halves, split at a middle space.
            let mid = text.len() / 2;
            let split = text.as_bytes()[mid..]
                .iter()
                .position(|b| *b == b' ')
                .map(|i| mid + i);
            match split.map(|i| (&text[..i], &text[i + 1..])) {
                Some((first, second)) if !first.is_empty() && !second.is_empty() => {
                    if self
                        .speak_once(first)
                        .and_then(|()| self.speak_once(second))
                        .is_err()
                    {
                        self.ok = false;
                        self.err = Some(why);
                    }
                }
                _ => {
                    self.ok = false;
                    self.err = Some(why);
                }
            }
        }
    }

    fn speak_once(&mut self, text: &str) -> Result<(), &'static str> {
        if self.live {
            match say_live(text) {
                Ok(true) => return Ok(()),
                Ok(false) => self.live = false,
                Err(why) => return Err(why),
            }
        }
        say(text)
    }
}

/// Why [`answer_live`] gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerError {
    /// A remote model is active: the words would leave the device.
    RemoteActive,
    /// No local model is selected / ready, or it could not be loaded.
    NoLocalModel,
    /// The model ran and produced nothing.
    NoAnswer,
}

impl AnswerError {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RemoteActive => {
                "a remote model is active; spoken words would leave the device (llm priority local-only)"
            }
            Self::NoLocalModel => "no local model is ready to answer (llm status)",
            Self::NoAnswer => "the local model gave no answer",
        }
    }
}

/// One answer from the LOCAL selected model, streamed (2026-12-13): every
/// piece of text goes to `on_text` as it is generated and, with `speak`,
/// is spoken phrase by phrase while the rest is still being generated
/// (`PhraseVoice`).  Plain chat in the model's own template: never a plan,
/// a tool or a command.  The console verb `listen talk` and Python
/// `_audio.answer` both come through here, so the rules are the same.
/// Returns the answer length in `out` and why the voice stopped, if it did.
pub fn answer_live(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    speak: bool,
    on_text: &mut dyn FnMut(&[u8]),
) -> Result<(usize, Option<&'static str>), AnswerError> {
    answer_live_ctl(system, user, max_tokens, out, speak, on_text, &mut || true)
}

/// [`answer_live`] with a caller's say in whether it goes on (2026-12-14,
/// Python `await voice.aio.ask`): `keep_going` is called at every progress
/// step and after every token; the first `false` stops the generation
/// (`AnswerError::NoAnswer`).  It runs BETWEEN two tokens, where no pool
/// job is in flight - the same point the phrase voice synthesises at.
pub fn answer_live_ctl(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    speak: bool,
    on_text: &mut dyn FnMut(&[u8]),
    keep_going: &mut dyn FnMut() -> bool,
) -> Result<(usize, Option<&'static str>), AnswerError> {
    use crate::kernel::{llm_engine, llm_runtime};
    let stopped = core::cell::Cell::new(false);
    let keep_going = core::cell::RefCell::new(keep_going);
    let poll = || {
        if !stopped.get() && !(*keep_going.borrow_mut())() {
            stopped.set(true);
        }
        !stopped.get()
    };
    let priority = llm_runtime::priority();
    if priority.allows_remote() && crate::kernel::llm_remote::is_configured_cached() {
        return Err(AnswerError::RemoteActive);
    }
    if !(priority.allows_local() && llm_runtime::interactive_ready()) {
        return Err(AnswerError::NoLocalModel);
    }
    let now = crate::drivers::timer::Timer::new().ticks();
    if !llm_engine::is_loaded() && llm_engine::load_selected_model(now).is_err() {
        return Err(AnswerError::NoLocalModel);
    }
    let prompt = llm_engine::format_chat_prompt(system, user);
    let mut pending: Vec<u8> = Vec::new();
    let mut voice = PhraseVoice::new();
    // Synthesis runs on this thread between two tokens (no pool job is in
    // flight there); on the 5B the phrase is only queued, so the model goes
    // on generating while the phrase is heard.
    let r = llm_engine::infer_with_token_stream(
        prompt.as_str(),
        max_tokens,
        now,
        out,
        |_| {
            if poll() {
                Ok(())
            } else {
                Err(llm_engine::EngineErrorCode::Cancelled)
            }
        },
        |tok: &[u8]| {
            on_text(tok);
            if !poll() {
                return;
            }
            if speak {
                pending.extend_from_slice(tok);
                while let Some(cut) = crate::kernel::speech_endpoint::phrase_cut(&pending) {
                    voice.speak(&pending[..cut]);
                    pending.drain(..cut);
                }
            }
        },
    );
    let n = match r {
        Ok(n) => n.min(out.len()),
        Err(_) => {
            pending.fill(0);
            return Err(AnswerError::NoAnswer);
        }
    };
    // What was still waiting for its phrase end.
    voice.speak(&pending);
    pending.fill(0);
    if out[..n].iter().all(u8::is_ascii_whitespace) {
        return Err(AnswerError::NoAnswer);
    }
    Ok((n, voice.err))
}

/// Record one turn into RAM: up to `WAIT_S` for speech to start, 300 ms of
/// pre-roll kept, ends after 700 ms of quiet or `MAX_S`.  Returns 48 kHz
/// mono 16-bit PCM (empty when nobody spoke).  Ctrl-C (the busy-cancel
/// latch) stops it.
pub fn record_turn() -> Result<Vec<u8>, &'static str> {
    // Capture re-initialises the codec: no live playback may be running.
    live_finish();
    // A person pressed a GUI button or typed the command: the capability is
    // theirs; the master switch and the agent rule still apply.
    crate::kernel::speech_policy::allow_capture(true, false, true, "speech/listen")?;
    let r = record_turn_inner();
    crate::kernel::speech_policy::capture_stopped();
    r
}

fn record_turn_inner() -> Result<Vec<u8>, &'static str> {
    if !audio_out::audio_init(RATE, 1, 16) {
        return Err("listen: audio init failed");
    }
    if !audio_out::audio_record_start() {
        return Err("listen: microphone start failed");
    }
    let max_bytes = (RATE as usize) * 2 * (MAX_S as usize + 1);
    let mut out: Vec<u8> = Vec::new();
    if out.try_reserve_exact(max_bytes).is_err() {
        let _ = audio_out::audio_record_stop();
        return Err("listen: not enough memory");
    }
    let mut ep = Endpointer::new(FRAME_MS, 700, MIN_SPEECH_MS, MAX_S);
    let ring_frames = ((PREROLL_MS + MIN_SPEECH_MS) / FRAME_MS) as usize;
    let mut ring: Vec<u8> = Vec::new();
    let mut frame = [0u8; FRAME_BYTES];
    let mut have = 0usize;
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let start = crate::arch::aarch64::counter_value();
    let wait_deadline = freq * u64::from(WAIT_S);
    let hard_deadline = freq * u64::from(WAIT_S + MAX_S + 2);
    let result = loop {
        let n = audio_out::audio_read_bytes(&mut frame[have..]);
        have += n;
        let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(start);
        if crate::kernel::busy_cancel_latch::BUSY_CANCEL.take() {
            break Err("listen: cancelled");
        }
        if have < FRAME_BYTES {
            if n == 0 {
                if ep.state() == Turn::Wait && elapsed > wait_deadline {
                    break Ok(());
                }
                if elapsed > hard_deadline {
                    break Ok(());
                }
                crate::kernel::fault::pet_tick();
                core::hint::spin_loop();
            }
            continue;
        }
        have = 0;
        let before = ep.state();
        let state = ep.feed(rms(&frame));
        if before == Turn::Wait {
            ring.extend_from_slice(&frame);
            if ring.len() > ring_frames * FRAME_BYTES {
                ring.drain(..FRAME_BYTES);
            }
            if state == Turn::Speech {
                out.extend_from_slice(&ring);
                ring.fill(0);
                ring.clear();
            } else if elapsed > wait_deadline {
                break Ok(());
            }
        } else if out.len() + FRAME_BYTES <= max_bytes {
            out.extend_from_slice(&frame);
        }
        if state == Turn::Done {
            break Ok(());
        }
    };
    let _ = audio_out::audio_record_stop();
    ring.fill(0);
    frame.fill(0);
    match result {
        Ok(()) if ep.state() == Turn::Wait => {
            out.fill(0);
            out.clear();
            Ok(out)
        }
        Ok(()) => Ok(out),
        Err(e) => {
            out.fill(0);
            Err(e)
        }
    }
}

/// Record a turn and transcribe it into `text` (empty = nobody spoke).
#[cfg(feature = "stt")]
pub fn listen_turn(text: &mut String) -> Result<(), &'static str> {
    use crate::kernel::stt_engine;
    // Lazy-load the image-staged pack before recording (board 2026-12-13):
    // a refusal here made a fresh boot's first turn fail although the 5B
    // image stages Whisper.
    if stt_engine::ensure_loaded().is_err() {
        return Err("listen: no speech model loaded (listen load <lba>)");
    }
    let mut pcm = record_turn()?;
    if pcm.is_empty() {
        return Ok(());
    }
    let mut cancel = || crate::kernel::busy_cancel_latch::BUSY_CANCEL.take();
    let r = stt_engine::listen_pcm(&pcm, RATE, 1, text, &mut cancel);
    pcm.fill(0);
    r.map(|_| ()).map_err(stt_engine::ListenError::as_str)
}

#[cfg(not(feature = "stt"))]
pub fn listen_turn(_text: &mut String) -> Result<(), &'static str> {
    Err("listen: this build has no speech recognition (feature `stt`)")
}
