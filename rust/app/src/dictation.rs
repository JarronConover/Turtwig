/*! Dictation: the microphone records into memory, and Whisper (whisper.cpp, on this Mac, on the GPU) turns it
into text for the message box. The model downloads once into `dictation.model_dir`. */

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const RATE: u32 = 16_000;

/** A recording in progress: dropping it stops the microphone. */
pub struct Recorder {
    _stream: Option<cpal::Stream>,
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f32>>>,
    level: Arc<AtomicU32>,
    rate: u32,
    pub started: Instant,
}

impl Recorder {
    /** Starts recording from the default input device (macOS asks for the microphone the first time). */
    pub fn start() -> Result<Self, String> {
        let device = cpal::default_host().default_input_device().ok_or("no microphone")?;
        let config = device.default_input_config().map_err(|e| e.to_string())?;
        let (rate, channels) = (config.sample_rate(), config.channels().max(1) as usize);
        let samples = Arc::new(Mutex::new(Vec::with_capacity(rate as usize * 60)));
        let level = Arc::new(AtomicU32::new(0));
        let (s, l) = (samples.clone(), level.clone());
        let take = move |mono: &mut dyn Iterator<Item = f32>| {
            let mut buf = s.lock().unwrap();
            let from = buf.len();
            buf.extend(mono);
            let chunk = &buf[from..];
            if !chunk.is_empty() {
                let rms = (chunk.iter().map(|x| x * x).sum::<f32>() / chunk.len() as f32).sqrt();
                l.store(rms.to_bits(), Ordering::Relaxed);
            }
        };
        let err = |e: cpal::Error| eprintln!("dictation: {e}");
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(
                config.into(),
                move |d: &[f32], _: &_| take(&mut d.chunks(channels).map(|f| f.iter().sum::<f32>() / channels as f32)),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream(
                config.into(),
                move |d: &[i16], _: &_| take(&mut d.chunks(channels).map(|f| f.iter().map(|&x| x as f32 / 32768.).sum::<f32>() / channels as f32)),
                err,
                None,
            ),
            cpal::SampleFormat::I32 => device.build_input_stream(
                config.into(),
                move |d: &[i32], _: &_| take(&mut d.chunks(channels).map(|f| f.iter().map(|&x| x as f32 / 2147483648.).sum::<f32>() / channels as f32)),
                err,
                None,
            ),
            other => return Err(format!("unsupported microphone format {other:?}")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Recorder { _stream: Some(stream), stop: Arc::default(), samples, level, rate, started: Instant::now() })
    }

    /** Plays a 16 kHz mono float WAV in as if the microphone heard it, in real time (for testing). */
    pub fn from_wav(path: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let data = bytes.windows(4).position(|w| w == b"data").ok_or("not a WAV")? + 8;
        let audio: Vec<f32> = bytes[data..].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let (samples, level, stop) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (s, l, st) = (samples.clone(), level.clone(), stop.clone());
        std::thread::spawn(move || {
            for chunk in audio.chunks(RATE as usize / 10) {
                if st.load(Ordering::Relaxed) {
                    break;
                }
                let rms = (chunk.iter().map(|x| x * x).sum::<f32>() / chunk.len() as f32).sqrt();
                l.store(rms.to_bits(), Ordering::Relaxed);
                s.lock().unwrap().extend_from_slice(chunk);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            l.store(0, Ordering::Relaxed);
        });
        Ok(Recorder { _stream: None, stop, samples, level, rate: RATE, started: Instant::now() })
    }

    /** The newest chunk's loudness, 0 to 1 (speech is around 0.02 to 0.2). */
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /** Stops the microphone; the audio as 16 kHz mono. */
    pub fn finish(self) -> Vec<f32> {
        self.stop.store(true, Ordering::Relaxed);
        let samples = std::mem::take(&mut *self.samples.lock().unwrap());
        let rate = self.rate;
        drop(self);
        resample(&samples, rate, RATE)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/** Linear resampling: plenty for speech going to Whisper. */
fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || x.is_empty() {
        return x.to_vec();
    }
    let n = (x.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..n)
        .map(|i| {
            let p = i as f64 * step;
            let j = p as usize;
            let t = (p - j as f64) as f32;
            let a = x[j.min(x.len() - 1)];
            let b = x[(j + 1).min(x.len() - 1)];
            a + (b - a) * t
        })
        .collect()
}

/** What `dictation` in settings says. */
#[derive(Clone)]
pub struct Options {
    pub model: PathBuf,
    pub url: String,
    pub language: Option<String>,
    pub prompt: String,
    pub threads: i32,
}

impl Options {
    pub fn from(v: &serde_json::Value) -> Self {
        let s = |k: &str, d: &str| v.get(k).and_then(serde_json::Value::as_str).unwrap_or(d).to_string();
        let dir = crate::script::expand(&s("model_dir", "~/.agent-box/models"));
        let file = s("model", "ggml-large-v3-turbo-q8_0.bin");
        let url = s("model_url", "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{model}").replace("{model}", &file);
        let language = Some(s("language", "en")).filter(|l| !l.is_empty() && l != "auto");
        let threads = v.get("threads").and_then(serde_json::Value::as_i64).unwrap_or(8) as i32;
        Options { model: PathBuf::from(dir).join(file), url, language, prompt: s("prompt", ""), threads }
    }
}

static DOWNLOAD: Mutex<()> = Mutex::new(());
static DOWNLOADING: AtomicBool = AtomicBool::new(false);
static PROGRESS: AtomicU32 = AtomicU32::new(0);

/** While the model downloads: the percent done. */
pub fn download_progress() -> Option<u32> {
    DOWNLOADING.load(Ordering::Relaxed).then(|| PROGRESS.load(Ordering::Relaxed))
}

/** Downloads the model if it isn't there yet (one download at a time). Blocking. */
pub fn ensure_model(o: &Options) -> Result<(), String> {
    let _one = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    if o.model.exists() {
        return Ok(());
    }
    PROGRESS.store(0, Ordering::Relaxed);
    DOWNLOADING.store(true, Ordering::Relaxed);
    let r = download(o, &PROGRESS);
    DOWNLOADING.store(false, Ordering::Relaxed);
    r
}

fn download(o: &Options, progress: &AtomicU32) -> Result<(), String> {
    let dir = o.model.parent().ok_or("bad model path")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = o.model.with_extension("part");
    let total = head_length(&o.url);
    let mut child = std::process::Command::new("curl")
        .args(["-sSfL", "--retry", "3", "-o"])
        .arg(&part)
        .arg(&o.url)
        .spawn()
        .map_err(|e| e.to_string())?;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                let _ = std::fs::remove_file(&part);
                return Err(format!("couldn't download the speech model ({status})"));
            }
            break;
        }
        if let (Some(total), Ok(m)) = (total, std::fs::metadata(&part)) {
            progress.store((m.len() * 100 / total.max(1)).min(99) as u32, Ordering::Relaxed);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    std::fs::rename(&part, &o.model).map_err(|e| e.to_string())
}

fn head_length(url: &str) -> Option<u64> {
    let out = std::process::Command::new("curl").args(["-sSIL", url]).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
        .filter_map(|v| v.parse().ok())
        .last()
}

/** The loaded model, kept for the next recording. */
static MODEL: OnceLock<Mutex<Option<(PathBuf, Arc<WhisperContext>)>>> = OnceLock::new();

/** Loads the model (once per path). Blocking: about a second. */
pub fn load(path: &Path) -> Result<Arc<WhisperContext>, String> {
    let slot = MODEL.get_or_init(|| Mutex::new(None));
    let mut slot = slot.lock().unwrap();
    if let Some((p, ctx)) = slot.as_ref() {
        if p == path {
            return Ok(ctx.clone());
        }
    }
    whisper_rs::install_logging_hooks();
    let ctx = Arc::new(WhisperContext::new_with_params(path, WhisperContextParameters::default()).map_err(|e| e.to_string())?);
    *slot = Some((path.to_path_buf(), ctx.clone()));
    Ok(ctx)
}

/** The words in `audio` (16 kHz mono). Blocking. */
pub fn transcribe(o: &Options, audio: &[f32]) -> Result<String, String> {
    // Under a third of a second, or never louder than a whisper: nothing said.
    let peak = audio.iter().fold(0f32, |m, x| m.max(x.abs()));
    if audio.len() < RATE as usize / 3 || peak < 0.01 {
        return Ok(String::new());
    }
    let ctx = load(&o.model)?;
    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    p.set_language(o.language.as_deref());
    p.set_n_threads(o.threads);
    p.set_no_context(true);
    p.set_suppress_blank(true);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    if !o.prompt.is_empty() {
        p.set_initial_prompt(&o.prompt);
    }
    // Whisper works on 30 s windows: pad short clips with silence, which it handles better than a cut.
    let mut padded;
    let audio = if audio.len() < RATE as usize {
        padded = audio.to_vec();
        padded.resize(RATE as usize + RATE as usize / 10, 0.);
        &padded[..]
    } else {
        audio
    };
    state.full(p, audio).map_err(|e| e.to_string())?;
    let mut text = String::new();
    for seg in state.as_iter() {
        if seg.no_speech_probability() > 0.8 {
            continue;
        }
        if let Ok(s) = seg.to_str_lossy() {
            text.push_str(&s);
        }
    }
    Ok(clean(&text))
}

/** Drops Whisper's non-speech markers ("[BLANK_AUDIO]", "(keyboard clicking)": bracketed, or in parentheses and
all lowercase) and extra spaces. */
fn clean(text: &str) -> String {
    let mut out = text.to_string();
    for (open, close) in [('[', ']'), ('(', ')')] {
        let mut from = 0;
        while let Some(i) = out[from..].find(open).map(|i| i + from) {
            let Some(j) = out[i..].find(close).map(|j| j + i) else { break };
            let inside = &out[i + 1..j];
            if open == '[' || !inside.chars().any(|c| c.is_uppercase() || c.is_ascii_digit()) {
                out.replace_range(i..=j, " ");
                from = i;
            } else {
                from = j + 1;
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn markers_and_spacing_come_out() {
        assert_eq!(super::clean(" [BLANK_AUDIO]  Fix the  build. (keyboard clicking)"), "Fix the build.");
        assert_eq!(super::clean("Open the MR (the one from Tuesday)."), "Open the MR (the one from Tuesday).");
    }

    #[test]
    fn resampling_keeps_the_length_in_time() {
        let x: Vec<f32> = (0..48_000).map(|i| (i as f32 / 48.).sin()).collect();
        assert_eq!(super::resample(&x, 48_000, 16_000).len(), 16_000);
    }
}

#[cfg(test)]
mod model_tests {
    /** ABX_DICT_WAV=<16 kHz mono f32 WAV> cargo test --release -- --ignored transcribes_a_recording --nocapture */
    #[test]
    #[ignore]
    fn transcribes_a_recording() {
        let path = std::env::var("ABX_DICT_WAV").expect("ABX_DICT_WAV");
        let bytes = std::fs::read(path).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let audio: Vec<f32> = bytes[data..].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let o = super::Options::from(&serde_json::json!({"prompt": std::env::var("ABX_DICT_PROMPT").unwrap_or_default()}));
        let t = std::time::Instant::now();
        super::load(&o.model).unwrap();
        let loaded = t.elapsed();
        let text = super::transcribe(&o, &audio).unwrap();
        println!("load {loaded:?}, transcribe {:?} for {:.1}s: {text}", t.elapsed() - loaded, audio.len() as f32 / 16000.);
        assert!(!text.is_empty());
    }
}
