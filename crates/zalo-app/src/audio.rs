use std::collections::{HashSet, VecDeque};
use std::f32::consts::TAU;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use rodio::buffer::SamplesBuffer;
use rodio::cpal::{
    self,
    traits::{DeviceTrait, HostTrait},
};
use rodio::source::{FadeIn, FadeOut, Mix, SineWave, TakeDuration, from_iter};
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source};

pub fn list_audio_output_devices() -> Vec<(String, String)> {
    let host = cpal::default_host();
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    for device in devices {
        let Ok(id) = device.id() else {
            continue;
        };
        let id_str = id.to_string();
        if id_str.trim().is_empty() || !seen_ids.insert(id_str.clone()) {
            continue;
        }
        let display_name = match device.description() {
            Ok(desc) => {
                let name = desc.name().trim();
                if name.is_empty() {
                    id_str.clone()
                } else {
                    name.to_string()
                }
            }
            Err(_) => id_str.clone(),
        };
        out.push((id_str, display_name));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationTone {
    #[default]
    DefaultChime,
    SoftPop,
    BellDouble,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioPlaybackSnapshot {
    pub msg_id: Option<String>,
    pub thread_key: Option<(String, u8)>,
    pub sender_label: String,
    pub is_playing: bool,
    pub is_paused: bool,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub speed: f32,
    pub last_error: Option<String>,
    pub last_completed_msg_id: Option<String>,
}

impl Default for AudioPlaybackSnapshot {
    fn default() -> Self {
        Self {
            msg_id: None,
            thread_key: None,
            sender_label: String::new(),
            is_playing: false,
            is_paused: false,
            position_secs: 0.0,
            duration_secs: 0.0,
            speed: 1.0,
            last_error: None,
            last_completed_msg_id: None,
        }
    }
}

impl AudioPlaybackSnapshot {
    fn clear_track(&mut self) {
        self.msg_id = None;
        self.thread_key = None;
        self.sender_label.clear();
        self.is_playing = false;
        self.is_paused = false;
        self.position_secs = 0.0;
        self.duration_secs = 0.0;
        self.last_error = None;
        self.last_completed_msg_id = None;
    }
}

enum AudioCmd {
    PlayVoice {
        msg_id: String,
        bytes: Vec<u8>,
        speed: f32,
        fallback_duration_secs: f32,
        thread_key: Option<(String, u8)>,
        sender_label: String,
        reply: mpsc::SyncSender<Result<()>>,
    },
    TogglePause,
    Stop,
    SetSpeed(f32),
    SeekFraction(f32),
    PlayNotificationChime {
        tone: NotificationTone,
        volume: f32,
    },
    PlaySpeakerTestTone {
        volume: f32,
    },
    StartRingtone {
        volume: f32,
    },
    StopRingtone,
    StartRingback {
        volume: f32,
    },
    StopRingback,
    StartVoipPlayback {
        queue: Arc<Mutex<VecDeque<f32>>>,
        sample_rate: u32,
        channels: u16,
        muted: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    },
    StopVoipPlayback,
    PushLoopbackPcm {
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
    },
    StopLoopback,
    SetOutputDevice(Option<String>),
    ReopenOutputDevice,
    ReleaseIdleOutput,
    Shutdown,
}

struct VoipStreamHandle {
    queue: Arc<Mutex<VecDeque<f32>>>,
    channels: u16,
    max_queue_samples: usize,
    stopped: Arc<AtomicBool>,
}

pub struct AudioEngine {
    cmd_tx: mpsc::Sender<AudioCmd>,
    snapshot: Arc<Mutex<AudioPlaybackSnapshot>>,
    state_notify: Arc<tokio::sync::Notify>,
    voip_handle: Arc<Mutex<Option<VoipStreamHandle>>>,
    voip_muted: Arc<AtomicBool>,
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot::default()));
        let state_notify = Arc::new(tokio::sync::Notify::new());
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_notify = Arc::clone(&state_notify);

        let _ = thread::Builder::new()
            .name("zalo-audio".to_string())
            .spawn(move || audio_worker_loop(cmd_rx, worker_snapshot, worker_notify));

        Self {
            cmd_tx,
            snapshot,
            state_notify,
            voip_handle: Arc::new(Mutex::new(None)),
            voip_muted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn state_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.state_notify)
    }

    pub fn play_voice(
        &self,
        msg_id: String,
        bytes: Vec<u8>,
        speed: f32,
        fallback_duration_secs: f32,
    ) -> Result<()> {
        self.play_voice_with_context(
            msg_id,
            bytes,
            speed,
            fallback_duration_secs,
            None,
            String::new(),
        )
    }

    pub fn play_voice_with_context(
        &self,
        msg_id: String,
        bytes: Vec<u8>,
        speed: f32,
        fallback_duration_secs: f32,
        thread_key: Option<(String, u8)>,
        sender_label: String,
    ) -> Result<()> {
        let clean_speed = clamp_speed(speed);
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.cmd_tx
            .send(AudioCmd::PlayVoice {
                msg_id,
                bytes,
                speed: clean_speed,
                fallback_duration_secs: fallback_duration_secs.max(0.0),
                thread_key,
                sender_label,
                reply: reply_tx,
            })
            .map_err(|_| anyhow!("Luồng âm thanh đã ngừng hoạt động"))?;
        let res = reply_rx
            .recv()
            .map_err(|_| anyhow!("Không nhận được phản hồi từ bộ phát âm thanh"))?;
        self.state_notify.notify_one();
        res
    }

    /// Plays in-memory WAV bytes for recorded voice preview using the active playback controls.
    pub fn play_preview_bytes(&self, id: String, wav_bytes: Vec<u8>) {
        let speed = self.snapshot().speed;
        let _ = self.play_voice_with_context(
            id,
            wav_bytes,
            speed,
            0.0,
            None,
            "Nghe thử ghi âm".to_string(),
        );
    }

    pub fn toggle_pause(&self) {
        if let Ok(mut snap) = self.snapshot.lock()
            && snap.msg_id.is_some()
            && snap.last_error.is_none()
            && (snap.is_playing || snap.is_paused)
        {
            snap.is_paused = !snap.is_paused;
            snap.is_playing = !snap.is_paused;
        }
        if self.cmd_tx.send(AudioCmd::TogglePause).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn stop(&self) {
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.clear_track();
        }
        if self.cmd_tx.send(AudioCmd::Stop).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn set_speed(&self, speed: f32) {
        let clean = clamp_speed(speed);
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.speed = clean;
        }
        if self.cmd_tx.send(AudioCmd::SetSpeed(clean)).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn seek_fraction(&self, frac: f32) {
        let clamped = frac.clamp(0.0, 1.0);
        if let Ok(mut snap) = self.snapshot.lock()
            && snap.msg_id.is_some()
            && snap.duration_secs > 0.0
        {
            snap.position_secs = clamped * snap.duration_secs;
        }
        if self.cmd_tx.send(AudioCmd::SeekFraction(clamped)).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn snapshot(&self) -> AudioPlaybackSnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn play_notification_chime(&self) {
        self.play_notification_chime_with(NotificationTone::DefaultChime, 1.0);
    }

    pub fn play_notification_chime_preview(&self) {
        self.play_notification_chime();
    }

    pub fn play_notification_chime_with(&self, tone: NotificationTone, volume: f32) -> bool {
        let clean_volume = clamp_volume(volume);
        if clean_volume <= 0.001 {
            return false;
        }
        let sent = self
            .cmd_tx
            .send(AudioCmd::PlayNotificationChime {
                tone,
                volume: clean_volume,
            })
            .is_ok();
        if sent {
            self.state_notify.notify_one();
        }
        sent
    }

    pub fn play_speaker_test_tone(&self, volume: f32) -> bool {
        let effective_volume = normalize_speaker_test_volume(volume);
        if effective_volume <= 0.001 {
            return false;
        }
        let sent = self
            .cmd_tx
            .send(AudioCmd::PlaySpeakerTestTone {
                volume: effective_volume,
            })
            .is_ok();
        if sent {
            self.state_notify.notify_one();
        }
        sent
    }

    pub fn push_loopback_pcm(&self, samples: Vec<f32>, sample_rate: u32, channels: u16) {
        if samples.is_empty() || sample_rate == 0 || channels == 0 {
            return;
        }
        if self
            .cmd_tx
            .send(AudioCmd::PushLoopbackPcm {
                samples,
                sample_rate,
                channels,
            })
            .is_ok()
        {
            self.state_notify.notify_one();
        }
    }

    pub fn stop_loopback(&self) {
        if self.cmd_tx.send(AudioCmd::StopLoopback).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn set_output_device(&self, device_id: Option<String>) {
        let clean_id = device_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        if self
            .cmd_tx
            .send(AudioCmd::SetOutputDevice(clean_id))
            .is_ok()
        {
            self.state_notify.notify_one();
        }
    }

    pub fn reopen_output_device(&self) {
        if self.cmd_tx.send(AudioCmd::ReopenOutputDevice).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn release_idle_output(&self) {
        let _ = self.cmd_tx.send(AudioCmd::ReleaseIdleOutput);
    }

    pub fn start_ringtone(&self, volume: f32) {
        let clean_volume = clamp_volume(volume);
        if self
            .cmd_tx
            .send(AudioCmd::StartRingtone {
                volume: clean_volume,
            })
            .is_ok()
        {
            self.state_notify.notify_one();
        }
    }

    pub fn stop_ringtone(&self) {
        if self.cmd_tx.send(AudioCmd::StopRingtone).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn start_ringback(&self, volume: f32) {
        let clean_volume = clamp_volume(volume);
        if self
            .cmd_tx
            .send(AudioCmd::StartRingback {
                volume: clean_volume,
            })
            .is_ok()
        {
            self.state_notify.notify_one();
        }
    }

    pub fn stop_ringback(&self) {
        if self.cmd_tx.send(AudioCmd::StopRingback).is_ok() {
            self.state_notify.notify_one();
        }
    }

    pub fn start_voip_playback(
        &self,
        sample_rate: u32,
        channels: u16,
        echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    ) {
        let safe_sr = sample_rate.max(1);
        let safe_ch = channels.max(1);
        let max_queue_samples = compute_voip_queue_cap(safe_sr, safe_ch);
        let queue = Arc::new(Mutex::new(VecDeque::with_capacity(max_queue_samples)));
        let stopped = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.voip_handle.lock() {
            if let Some(prev) = guard.take() {
                prev.stopped.store(true, Ordering::Release);
                if let Ok(mut q) = prev.queue.lock() {
                    q.clear();
                }
            }
            *guard = Some(VoipStreamHandle {
                queue: Arc::clone(&queue),
                channels: safe_ch,
                max_queue_samples,
                stopped: Arc::clone(&stopped),
            });
        }
        if self
            .cmd_tx
            .send(AudioCmd::StartVoipPlayback {
                queue,
                sample_rate: safe_sr,
                channels: safe_ch,
                muted: Arc::clone(&self.voip_muted),
                stopped,
                echo_ref,
            })
            .is_ok()
        {
            self.state_notify.notify_one();
        }
    }

    pub fn push_voip_pcm(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let (queue, max_samples, channels) = {
            let Ok(guard) = self.voip_handle.lock() else {
                return;
            };
            let Some(handle) = guard.as_ref() else {
                return;
            };
            if handle.stopped.load(Ordering::Acquire) {
                return;
            }
            (
                Arc::clone(&handle.queue),
                handle.max_queue_samples,
                usize::from(handle.channels),
            )
        };
        if let Ok(mut q) = queue.lock() {
            for &s in samples {
                q.push_back(if s.is_finite() {
                    s.clamp(-1.0, 1.0)
                } else {
                    0.0
                });
            }
            trim_voip_queue(&mut q, max_samples, channels);
        }
    }

    pub fn set_voip_playback_muted(&self, muted: bool) {
        self.voip_muted.store(muted, Ordering::Release);
    }

    pub fn stop_voip_playback(&self) {
        if let Ok(mut guard) = self.voip_handle.lock()
            && let Some(prev) = guard.take()
        {
            prev.stopped.store(true, Ordering::Release);
            if let Ok(mut q) = prev.queue.lock() {
                q.clear();
            }
        }
        if self.cmd_tx.send(AudioCmd::StopVoipPlayback).is_ok() {
            self.state_notify.notify_one();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.voip_handle.lock()
            && let Some(prev) = guard.take()
        {
            prev.stopped.store(true, Ordering::Release);
        }
        let _ = self.cmd_tx.send(AudioCmd::Shutdown);
    }
}

fn clamp_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Normalizes speaker test tone volume: treats `<= 0.001` as muted (`0.0`),
/// otherwise clamps audible playback to `[0.25, 1.0]`.
pub fn normalize_speaker_test_volume(volume: f32) -> f32 {
    let clean = clamp_volume(volume);
    if clean <= 0.001 {
        0.0
    } else {
        clean.clamp(0.25, 1.0)
    }
}

fn open_sink_from_device(
    device: cpal::Device,
    sink_error: Option<Arc<AtomicBool>>,
) -> Option<MixerDeviceSink> {
    let builder = DeviceSinkBuilder::from_device(device).ok()?;
    let mut sink = builder
        .with_error_callback(move |_err| {
            if let Some(ref err_flag) = sink_error {
                err_flag.store(true, Ordering::Release);
            }
        })
        .open_sink_or_fallback()
        .ok()?;
    sink.log_on_drop(false);
    Some(sink)
}

/// Opens a rodio `MixerDeviceSink` targeting `device_id` (`cpal::DeviceId::from_str`),
/// falling back to the system default output device and then any non-null output device.
pub fn open_output_sink(
    device_id: Option<&str>,
    sink_error: Option<Arc<AtomicBool>>,
) -> Option<MixerDeviceSink> {
    let host = cpal::default_host();
    if let Some(id_str) = device_id.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(parsed_id) = id_str.parse::<cpal::DeviceId>()
        && let Some(device) = host.device_by_id(&parsed_id)
        && let Some(sink) = open_sink_from_device(device, sink_error.clone())
    {
        return Some(sink);
    }

    if let Some(default_device) = host.default_output_device()
        && let Some(sink) = open_sink_from_device(default_device, sink_error.clone())
    {
        return Some(sink);
    }

    if let Ok(devices) = host.output_devices() {
        for device in devices {
            let is_non_null = device
                .description()
                .map(|desc| desc.driver().is_some_and(|drv| drv != "null"))
                .unwrap_or(false);
            if is_non_null
                && let Some(sink) = open_sink_from_device(device, sink_error.clone())
            {
                return Some(sink);
            }
        }
    }
    None
}

const WSOLA_SYNTH_HOP_FRAMES: usize = 1024;
const WSOLA_SEARCH_RADIUS: usize = 512;
const MAX_VOICE_PLAYBACK_SAMPLES: usize = 48_000 * 2 * 600;
const MAX_RINGTONE_DURATION: Duration = Duration::from_secs(60);
const MAX_RINGBACK_DURATION: Duration = Duration::from_secs(75);
const IDLE_OUTPUT_RELEASE_TIMEOUT: Duration = Duration::from_secs(10);
const VOIP_MAX_BUFFER_MS: usize = 160;

fn compute_voip_queue_cap(sample_rate: u32, channels: u16) -> usize {
    let ch = usize::from(channels.max(1));
    let raw = (sample_rate.max(1) as usize)
        .saturating_mul(ch)
        .saturating_mul(VOIP_MAX_BUFFER_MS)
        / 1000;
    ((raw / ch) * ch).max(ch)
}

fn trim_voip_queue(queue: &mut VecDeque<f32>, max_samples: usize, channels: usize) {
    if queue.len() <= max_samples {
        return;
    }
    let ch = channels.max(1);
    let excess = queue.len() - max_samples;
    let drop_count = if ch > 1 {
        excess.div_ceil(ch) * ch
    } else {
        excess
    };
    let actual_drop = drop_count.min(queue.len());
    queue.drain(..actual_drop);
}

/// Real-time low-latency PCM audio source for live VoIP playback.
pub struct VoipPcmSource {
    queue: Arc<Mutex<VecDeque<f32>>>,
    sample_rate: u32,
    channels: u16,
    max_queue_samples: usize,
    muted: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    max_echo_samples: usize,
    last_channel_samples: Vec<f32>,
    channel_cursor: u16,
    frame_acc: f32,
}

impl VoipPcmSource {
    pub fn new(
        queue: Arc<Mutex<VecDeque<f32>>>,
        sample_rate: u32,
        channels: u16,
        muted: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    ) -> Self {
        let safe_sr = sample_rate.max(1);
        let safe_ch = channels.max(1);
        let ch_usize = usize::from(safe_ch);
        let max_queue_samples = compute_voip_queue_cap(safe_sr, safe_ch);
        let max_echo_samples = (safe_sr as usize).saturating_mul(2).max(1);
        Self {
            queue,
            sample_rate: safe_sr,
            channels: safe_ch,
            max_queue_samples,
            muted,
            stopped,
            echo_ref,
            max_echo_samples,
            last_channel_samples: vec![0.0; ch_usize],
            channel_cursor: 0,
            frame_acc: 0.0,
        }
    }
}

impl Iterator for VoipPcmSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.stopped.load(Ordering::Acquire) {
            return None;
        }
        let ch_idx = usize::from(self.channel_cursor);
        let ch_count = usize::from(self.channels);
        let popped = if let Ok(mut q) = self.queue.lock() {
            if q.len() > self.max_queue_samples {
                trim_voip_queue(&mut q, self.max_queue_samples, ch_count);
            }
            q.pop_front()
        } else {
            None
        };

        let is_muted = self.muted.load(Ordering::Acquire);
        let played = match popped {
            Some(raw) => {
                let clean = if raw.is_finite() {
                    raw.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                if is_muted {
                    self.last_channel_samples[ch_idx] = 0.0;
                    0.0
                } else {
                    self.last_channel_samples[ch_idx] = clean;
                    clean
                }
            }
            None => {
                if is_muted {
                    self.last_channel_samples[ch_idx] = 0.0;
                    0.0
                } else {
                    let decayed = self.last_channel_samples[ch_idx] * 0.95;
                    let clamped = if decayed.abs() < 1e-6 { 0.0 } else { decayed };
                    self.last_channel_samples[ch_idx] = clamped;
                    clamped
                }
            }
        };

        self.frame_acc += played;
        self.channel_cursor += 1;
        if self.channel_cursor >= self.channels {
            let mono = self.frame_acc / f32::from(self.channels);
            self.frame_acc = 0.0;
            self.channel_cursor = 0;
            if let Some(ref echo_ref) = self.echo_ref
                && let Ok(mut echo_q) = echo_ref.lock()
            {
                while echo_q.len() >= self.max_echo_samples {
                    echo_q.pop_front();
                }
                echo_q.push_back(mono);
            }
        }

        Some(played)
    }
}

impl Source for VoipPcmSource {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(self.channels).expect("nonzero channels")
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(self.sample_rate).expect("nonzero sample rate")
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Pitch-preserving Waveform Similarity Overlap-Add (WSOLA) audio source.
pub struct TimeStretchSource {
    samples: Arc<Vec<f32>>,
    sample_rate: u32,
    channels: u16,
    total_frames: usize,
    hop_frames: usize,
    win_frames: usize,
    search_radius: usize,
    hann: Vec<f32>,
    speed_bits: Arc<AtomicU32>,
    current_source_frame: Arc<AtomicU64>,
    analysis_pos: f64,
    prev_placed_pos: usize,
    initialized: bool,
    overlap_tail: Vec<f32>,
    out_buf: Vec<f32>,
    out_cursor: usize,
    finished: bool,
}

impl TimeStretchSource {
    pub fn new(
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u16,
        speed_bits: Arc<AtomicU32>,
        current_source_frame: Arc<AtomicU64>,
    ) -> Self {
        Self::from_arc(
            Arc::new(samples),
            sample_rate,
            channels,
            speed_bits,
            current_source_frame,
        )
    }

    fn from_arc(
        samples: Arc<Vec<f32>>,
        sample_rate: u32,
        channels: u16,
        speed_bits: Arc<AtomicU32>,
        current_source_frame: Arc<AtomicU64>,
    ) -> Self {
        let safe_sr = sample_rate.max(1);
        let safe_ch = channels.max(1);
        let ch_usize = usize::from(safe_ch);
        let total_frames = samples.len() / ch_usize;
        let hop_frames = if total_frames >= WSOLA_SYNTH_HOP_FRAMES * 2 {
            WSOLA_SYNTH_HOP_FRAMES
        } else if total_frames >= 64 {
            (total_frames / 4).max(16)
        } else {
            0
        };
        let win_frames = hop_frames * 2;
        let search_radius = if hop_frames > 0 {
            (hop_frames / 2).clamp(16, WSOLA_SEARCH_RADIUS)
        } else {
            0
        };
        let hann = if win_frames > 0 {
            (0..win_frames)
                .map(|n| 0.5 * (1.0 - (TAU * (n as f32) / (win_frames as f32)).cos()))
                .collect()
        } else {
            Vec::new()
        };
        let overlap_tail = vec![0.0; hop_frames * ch_usize];
        let out_buf = Vec::with_capacity(hop_frames * ch_usize);

        Self {
            samples,
            sample_rate: safe_sr,
            channels: safe_ch,
            total_frames,
            hop_frames,
            win_frames,
            search_radius,
            hann,
            speed_bits,
            current_source_frame,
            analysis_pos: 0.0,
            prev_placed_pos: 0,
            initialized: false,
            overlap_tail,
            out_buf,
            out_cursor: 0,
            finished: total_frames == 0,
        }
    }

    #[inline]
    fn frame_mono(&self, frame_idx: usize) -> f32 {
        let ch = usize::from(self.channels);
        let base = frame_idx * ch;
        let mut sum = 0.0_f32;
        for c in 0..ch {
            sum += self.samples[base + c];
        }
        sum / (ch as f32)
    }

    fn normalized_cross_correlation(&self, ref_start: usize, cand_start: usize, len: usize, step: usize) -> f64 {
        let mut dot = 0.0_f64;
        let mut ref_e = 0.0_f64;
        let mut cand_e = 0.0_f64;
        let mut i = 0usize;
        while i < len {
            let r = f64::from(self.frame_mono(ref_start + i));
            let c = f64::from(self.frame_mono(cand_start + i));
            dot += r * c;
            ref_e += r * r;
            cand_e += c * c;
            i += step;
        }
        let denom = (ref_e * cand_e).sqrt();
        if denom <= 1e-9 {
            return if ref_start == cand_start { 1.0 } else { 0.0 };
        }
        (dot / denom).clamp(-1.0, 1.0)
    }

    fn find_best_match(&self, natural_next: usize, nominal: usize, max_start: usize) -> usize {
        let lo = nominal.saturating_sub(self.search_radius);
        let hi = (nominal + self.search_radius).min(max_start);
        if lo >= hi {
            return nominal.min(max_start);
        }

        let len = self.hop_frames;
        let radius_f = (self.search_radius.max(1)) as f64;
        let mut best_coarse = nominal;
        let mut best_coarse_score = f64::NEG_INFINITY;

        let mut cand = lo;
        while cand <= hi {
            let ncc = self.normalized_cross_correlation(natural_next, cand, len, 2);
            let penalty = 1e-4 * (cand.abs_diff(nominal) as f64 / radius_f);
            let score = ncc - penalty;
            if score > best_coarse_score {
                best_coarse_score = score;
                best_coarse = cand;
            }
            cand += 4;
        }
        if lo <= nominal && nominal <= hi {
            let ncc = self.normalized_cross_correlation(natural_next, nominal, len, 2);
            if ncc > best_coarse_score {
                best_coarse = nominal;
            }
        }

        let fine_lo = best_coarse.saturating_sub(4).max(lo);
        let fine_hi = (best_coarse + 4).min(hi);
        let mut best_pos = best_coarse;
        let mut best_score = f64::NEG_INFINITY;
        for c in fine_lo..=fine_hi {
            let ncc = self.normalized_cross_correlation(natural_next, c, len, 1);
            let penalty = 1e-4 * (c.abs_diff(nominal) as f64 / radius_f);
            let score = ncc - penalty;
            if score > best_score {
                best_score = score;
                best_pos = c;
            }
        }
        best_pos
    }

    fn synthesize_next_hop(&mut self) -> bool {
        if self.finished || self.total_frames == 0 {
            self.finished = true;
            return false;
        }
        let ch = usize::from(self.channels);
        self.out_buf.clear();
        self.out_cursor = 0;

        if self.hop_frames == 0 || self.win_frames > self.total_frames {
            let start = (self.analysis_pos.round() as usize).min(self.total_frames);
            if start >= self.total_frames {
                self.finished = true;
                return false;
            }
            self.out_buf
                .extend_from_slice(&self.samples[start * ch..self.total_frames * ch]);
            self.current_source_frame
                .store(self.total_frames as u64, Ordering::Relaxed);
            self.finished = true;
            return !self.out_buf.is_empty();
        }

        let speed = clamp_speed(f32::from_bits(self.speed_bits.load(Ordering::Relaxed)));
        let hop = self.hop_frames;
        let max_start = self.total_frames - self.win_frames;

        if !self.initialized {
            let start = (self.analysis_pos.round() as usize).min(max_start);
            self.out_buf
                .extend_from_slice(&self.samples[start * ch..(start + hop) * ch]);
            if start > 0 {
                let ramp = hop.min(32);
                for i in 0..ramp {
                    let g = (i as f32) / (ramp as f32);
                    for c in 0..ch {
                        self.out_buf[i * ch + c] *= g;
                    }
                }
            }
            for i in 0..hop {
                let w_fall = self.hann[hop + i];
                for c in 0..ch {
                    self.overlap_tail[i * ch + c] = self.samples[(start + hop + i) * ch + c] * w_fall;
                }
            }
            self.prev_placed_pos = start;
            self.initialized = true;
            self.current_source_frame
                .store(start as u64, Ordering::Relaxed);
            self.analysis_pos = (start as f64) + (hop as f64) * f64::from(speed);
            return true;
        }

        if self.analysis_pos >= self.total_frames.saturating_sub(hop) as f64 {
            self.out_buf.extend_from_slice(&self.overlap_tail);
            self.current_source_frame
                .store(self.total_frames as u64, Ordering::Relaxed);
            self.finished = true;
            return !self.out_buf.is_empty();
        }

        let nominal = (self.analysis_pos.round() as usize).min(max_start);
        let natural_next = (self.prev_placed_pos + hop).min(max_start);
        let placed = if (speed - 1.0).abs() < 1e-4 && nominal == natural_next {
            natural_next
        } else {
            self.find_best_match(natural_next, nominal, max_start)
        };

        self.out_buf.resize(hop * ch, 0.0);
        for i in 0..hop {
            let w_rise = self.hann[i];
            let w_fall = self.hann[hop + i];
            for c in 0..ch {
                let cur = self.samples[(placed + i) * ch + c];
                self.out_buf[i * ch + c] = self.overlap_tail[i * ch + c] + cur * w_rise;
                self.overlap_tail[i * ch + c] = self.samples[(placed + hop + i) * ch + c] * w_fall;
            }
        }

        self.prev_placed_pos = placed;
        self.current_source_frame
            .store(placed as u64, Ordering::Relaxed);
        self.analysis_pos += (hop as f64) * f64::from(speed);
        true
    }
}

impl Iterator for TimeStretchSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.out_cursor >= self.out_buf.len() && !self.synthesize_next_hop() {
            return None;
        }
        let sample = self.out_buf.get(self.out_cursor).copied()?;
        self.out_cursor += 1;
        Some(sample)
    }
}

impl Source for TimeStretchSource {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(self.channels).expect("nonzero channels")
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(self.sample_rate).expect("nonzero sample rate")
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        let speed = clamp_speed(f32::from_bits(self.speed_bits.load(Ordering::Relaxed)));
        let secs = (self.total_frames as f64 / f64::from(self.sample_rate)) / f64::from(speed);
        Some(Duration::from_secs_f64(secs.max(0.0)))
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), rodio::source::SeekError> {
        let target_frame = ((pos.as_secs_f64() * f64::from(self.sample_rate))
            .round()
            .max(0.0) as usize)
            .min(self.total_frames);
        self.analysis_pos = target_frame as f64;
        self.initialized = false;
        self.finished = target_frame >= self.total_frames;
        self.out_buf.clear();
        self.out_cursor = 0;
        self.overlap_tail.fill(0.0);
        self.current_source_frame
            .store(target_frame as u64, Ordering::Relaxed);
        Ok(())
    }
}

struct ActiveVoiceTrack {
    samples: Arc<Vec<f32>>,
    current_source_frame: Arc<AtomicU64>,
    speed_bits: Arc<AtomicU32>,
    sample_rate: u32,
    channels: u16,
    duration_secs: f32,
}

impl ActiveVoiceTrack {
    fn current_position_secs(&self) -> f32 {
        let frame = self.current_source_frame.load(Ordering::Relaxed);
        let secs = (frame as f64 / f64::from(self.sample_rate.max(1))) as f32;
        if self.duration_secs > 0.0 {
            secs.clamp(0.0, self.duration_secs)
        } else {
            secs.max(0.0)
        }
    }

    fn total_frames(&self) -> u64 {
        (self.samples.len() / usize::from(self.channels.max(1))) as u64
    }
}

#[derive(Clone)]
struct ActiveVoipPlayback {
    queue: Arc<Mutex<VecDeque<f32>>>,
    sample_rate: u32,
    channels: u16,
    muted: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
}

struct WorkerState {
    device_sink: Option<MixerDeviceSink>,
    voice_player: Option<Player>,
    chime_player: Option<Player>,
    ringtone_player: Option<Player>,
    ringtone_volume: Option<f32>,
    ringtone_started_at: Option<Instant>,
    ringback_player: Option<Player>,
    ringback_volume: Option<f32>,
    ringback_started_at: Option<Instant>,
    voip_player: Option<Player>,
    active_voip: Option<ActiveVoipPlayback>,
    loopback_player: Option<Player>,
    active_track: Option<ActiveVoiceTrack>,
    snapshot: Arc<Mutex<AudioPlaybackSnapshot>>,
    selected_output_device_id: Option<String>,
    sink_error: Arc<AtomicBool>,
    device_changed: Arc<AtomicBool>,
    state_notify: Arc<tokio::sync::Notify>,
}

impl WorkerState {
    fn open_sink(&self) -> Option<MixerDeviceSink> {
        open_output_sink(
            self.selected_output_device_id.as_deref(),
            Some(Arc::clone(&self.sink_error)),
        )
    }

    fn clear_reopen_flags(&self) {
        self.sink_error.store(false, Ordering::Release);
        self.device_changed.store(false, Ordering::Release);
    }

    fn ensure_sink(&mut self) -> Option<&MixerDeviceSink> {
        if self.device_sink.is_none() || self.take_reopen_needed() {
            if self.device_sink.is_some() {
                self.reopen_output_device_inner(true);
            } else {
                self.clear_reopen_flags();
                self.device_sink = self.open_sink();
            }
        }
        self.device_sink.as_ref()
    }

    fn take_reopen_needed(&self) -> bool {
        self.sink_error.load(Ordering::Acquire) || self.device_changed.load(Ordering::Acquire)
    }

    fn has_active_audio(&self) -> bool {
        self.voice_player.as_ref().is_some_and(|p| !p.empty())
            || self.chime_player.as_ref().is_some_and(|p| !p.empty())
            || self.ringtone_player.as_ref().is_some_and(|p| !p.empty())
            || self.ringtone_volume.is_some()
            || self.ringback_player.as_ref().is_some_and(|p| !p.empty())
            || self.ringback_volume.is_some()
            || self.voip_player.as_ref().is_some_and(|p| !p.empty())
            || self
                .active_voip
                .as_ref()
                .is_some_and(|v| !v.stopped.load(Ordering::Acquire))
            || self.loopback_player.as_ref().is_some_and(|p| !p.empty())
    }

    fn drop_finished_players(&mut self) {
        if self.voice_player.as_ref().is_some_and(Player::empty) {
            self.voice_player = None;
            self.active_track = None;
        }
        if self.chime_player.as_ref().is_some_and(Player::empty) {
            self.chime_player = None;
        }
        if self.ringtone_volume.is_none()
            && self.ringtone_player.as_ref().is_some_and(Player::empty)
        {
            self.ringtone_player = None;
        }
        if self.ringback_volume.is_none()
            && self.ringback_player.as_ref().is_some_and(Player::empty)
        {
            self.ringback_player = None;
        }
        if self.voip_player.as_ref().is_some_and(Player::empty) {
            self.voip_player = None;
            if self
                .active_voip
                .as_ref()
                .is_some_and(|v| v.stopped.load(Ordering::Acquire))
            {
                self.active_voip = None;
            }
        }
        if self.loopback_player.as_ref().is_some_and(Player::empty) {
            self.loopback_player = None;
        }
    }

    fn release_idle_output(&mut self) {
        self.sync_snapshot();
        self.drop_finished_players();
        if self.has_active_audio() {
            return;
        }
        self.voice_player = None;
        self.chime_player = None;
        self.ringtone_player = None;
        self.ringback_player = None;
        self.voip_player = None;
        self.loopback_player = None;
        self.active_track = None;
        self.device_sink = None;
        self.clear_reopen_flags();
    }

    fn reopen_output_device(&mut self) {
        self.reopen_output_device_inner(false);
    }

    fn reopen_output_device_inner(&mut self, open_if_idle: bool) {
        self.sync_snapshot();

        let resume_state = match (&self.voice_player, &self.active_track) {
            (Some(player), Some(track)) if !player.empty() => {
                let was_paused = player.is_paused();
                let resume_frame = track
                    .current_source_frame
                    .load(Ordering::Relaxed)
                    .min(track.total_frames());
                Some((was_paused, resume_frame))
            }
            _ => None,
        };

        let was_ringing_vol = self.ringtone_volume;
        let was_ringback_vol = self.ringback_volume;
        let was_voip = self
            .active_voip
            .as_ref()
            .filter(|v| !v.stopped.load(Ordering::Acquire))
            .cloned();

        if let Some(prev) = self.voice_player.take() {
            prev.stop();
        }
        if let Some(prev) = self.chime_player.take() {
            prev.stop();
        }
        if let Some(prev) = self.ringtone_player.take() {
            prev.stop();
        }
        if let Some(prev) = self.ringback_player.take() {
            prev.stop();
        }
        if let Some(prev) = self.voip_player.take() {
            prev.stop();
        }
        if let Some(prev) = self.loopback_player.take() {
            prev.stop();
        }
        self.device_sink = None;
        self.clear_reopen_flags();

        if !open_if_idle
            && resume_state.is_none()
            && was_ringing_vol.is_none()
            && was_ringback_vol.is_none()
            && was_voip.is_none()
        {
            return;
        }

        self.device_sink = self.open_sink();

        if let Some(vol) = was_ringing_vol {
            if let Some(device_sink) = &self.device_sink {
                let player = Player::connect_new(device_sink.mixer());
                player.append(build_ringtone_burst(vol));
                self.ringtone_player = Some(player);
                self.ringtone_volume = Some(vol);
            } else {
                self.ringtone_volume = None;
                self.ringtone_started_at = None;
            }
        }

        if let Some(vol) = was_ringback_vol {
            if let Some(device_sink) = &self.device_sink {
                let player = Player::connect_new(device_sink.mixer());
                player.append(build_ringback_burst(vol));
                self.ringback_player = Some(player);
                self.ringback_volume = Some(vol);
            } else {
                self.ringback_volume = None;
                self.ringback_started_at = None;
            }
        }

        if let Some(voip) = was_voip {
            if let Some(device_sink) = &self.device_sink {
                let source = VoipPcmSource::new(
                    voip.queue,
                    voip.sample_rate,
                    voip.channels,
                    voip.muted,
                    voip.stopped,
                    voip.echo_ref,
                );
                let player = Player::connect_new(device_sink.mixer());
                player.append(source);
                self.voip_player = Some(player);
            } else {
                self.voip_player = None;
            }
        }

        if let Some((was_paused, resume_frame)) = resume_state {
            if let (Some(device_sink), Some(track)) = (&self.device_sink, &self.active_track) {
                let mut stretched = TimeStretchSource::from_arc(
                    Arc::clone(&track.samples),
                    track.sample_rate,
                    track.channels,
                    Arc::clone(&track.speed_bits),
                    Arc::clone(&track.current_source_frame),
                );
                let seek_pos = Duration::from_secs_f64(
                    resume_frame as f64 / f64::from(track.sample_rate.max(1)),
                );
                let _ = stretched.try_seek(seek_pos);

                let player = Player::connect_new(device_sink.mixer());
                if was_paused {
                    player.pause();
                }
                player.append(stretched);
                self.voice_player = Some(player);

                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.is_paused = was_paused;
                    snap.is_playing = !was_paused;
                    snap.position_secs = track.current_position_secs();
                    snap.last_error = None;
                }
                self.state_notify.notify_one();
            } else {
                self.active_track = None;
                if let Ok(mut snap) = self.snapshot.lock() {
                    let msg_id = snap.msg_id.clone();
                    snap.clear_track();
                    snap.msg_id = msg_id;
                    snap.last_error = Some("Không tìm thấy thiết bị phát âm thanh".to_string());
                }
                self.state_notify.notify_one();
            }
        }
    }

    fn handle_cmd(&mut self, cmd: AudioCmd) -> bool {
        match cmd {
            AudioCmd::PlayVoice {
                msg_id,
                bytes,
                speed,
                fallback_duration_secs,
                thread_key,
                sender_label,
                reply,
            } => {
                let res = self.start_voice(
                    msg_id,
                    bytes,
                    speed,
                    fallback_duration_secs,
                    thread_key,
                    sender_label,
                );
                let _ = reply.send(res);
            }
            AudioCmd::TogglePause => {
                if let Some(player) = &self.voice_player
                    && !player.empty()
                {
                    if player.is_paused() {
                        player.play();
                    } else {
                        player.pause();
                    }
                    let paused = player.is_paused();
                    if let Ok(mut snap) = self.snapshot.lock() {
                        snap.is_paused = paused;
                        snap.is_playing = !paused;
                    }
                }
            }
            AudioCmd::Stop => {
                if let Some(player) = self.voice_player.take() {
                    player.stop();
                }
                self.active_track = None;
                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.clear_track();
                }
            }
            AudioCmd::SetSpeed(speed) => {
                if let Some(track) = &self.active_track {
                    track.speed_bits.store(speed.to_bits(), Ordering::Release);
                }
                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.speed = speed;
                }
            }
            AudioCmd::SeekFraction(frac) => {
                if let (Some(player), Some(track)) = (&self.voice_player, &self.active_track)
                    && track.duration_secs > 0.0
                    && !player.empty()
                {
                    let target_media_secs =
                        (frac.clamp(0.0, 1.0) * track.duration_secs).max(0.0);
                    let seek_pos = Duration::from_secs_f32(target_media_secs);
                    if player.try_seek(seek_pos).is_ok()
                        && let Ok(mut snap) = self.snapshot.lock()
                    {
                        snap.position_secs = target_media_secs;
                    }
                }
            }
            AudioCmd::PlayNotificationChime { tone, volume } => {
                let _ = self.play_chime(tone, volume);
            }
            AudioCmd::PlaySpeakerTestTone { volume } => {
                let _ = self.play_speaker_test_tone(volume);
            }
            AudioCmd::StartRingtone { volume } => {
                self.start_ringtone(volume);
            }
            AudioCmd::StopRingtone => {
                self.stop_ringtone();
            }
            AudioCmd::StartRingback { volume } => {
                self.start_ringback(volume);
            }
            AudioCmd::StopRingback => {
                self.stop_ringback();
            }
            AudioCmd::StartVoipPlayback {
                queue,
                sample_rate,
                channels,
                muted,
                stopped,
                echo_ref,
            } => {
                self.start_voip_playback(queue, sample_rate, channels, muted, stopped, echo_ref);
            }
            AudioCmd::StopVoipPlayback => {
                self.stop_voip_playback();
            }
            AudioCmd::PushLoopbackPcm {
                samples,
                sample_rate,
                channels,
            } => {
                self.push_loopback_pcm(samples, sample_rate, channels);
            }
            AudioCmd::StopLoopback => {
                self.stop_loopback();
            }
            AudioCmd::SetOutputDevice(device_id) => {
                let clean_id = device_id
                    .map(|id| id.trim().to_string())
                    .filter(|id| !id.is_empty());
                if self.selected_output_device_id != clean_id {
                    self.selected_output_device_id = clean_id;
                    if self.device_sink.is_some() || self.has_active_audio() {
                        self.reopen_output_device();
                    } else {
                        self.clear_reopen_flags();
                    }
                }
            }
            AudioCmd::ReopenOutputDevice => {
                if self.device_sink.is_some() || self.has_active_audio() {
                    self.reopen_output_device();
                } else {
                    self.clear_reopen_flags();
                }
            }
            AudioCmd::ReleaseIdleOutput => {
                self.release_idle_output();
            }
            AudioCmd::Shutdown => {
                self.stop_ringtone();
                self.stop_ringback();
                self.stop_voip_playback();
                self.stop_loopback();
                if let Some(prev) = self.voice_player.take() {
                    prev.stop();
                }
                if let Some(prev) = self.chime_player.take() {
                    prev.stop();
                }
                self.active_track = None;
                self.device_sink = None;
                return false;
            }
        }
        true
    }

    fn record_playback_error(&mut self, msg_id: String, err_msg: String) {
        if let Some(prev) = self.voice_player.take() {
            prev.stop();
        }
        self.active_track = None;
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.clear_track();
            snap.msg_id = Some(msg_id);
            snap.last_error = Some(err_msg);
        }
        self.state_notify.notify_one();
    }

    fn start_voice(
        &mut self,
        msg_id: String,
        bytes: Vec<u8>,
        speed: f32,
        fallback_duration_secs: f32,
        thread_key: Option<(String, u8)>,
        sender_label: String,
    ) -> Result<()> {
        let decoder = match decode_voice_bytes(bytes) {
            Ok(d) => d,
            Err(err) => {
                self.record_playback_error(msg_id, err.to_string());
                return Err(err);
            }
        };
        let sample_rate = decoder.sample_rate().get();
        let channels = decoder.channels().get();
        let decoded_dur = decoder
            .total_duration()
            .map(|d| d.as_secs_f32())
            .filter(|d| d.is_finite() && *d > 0.0);
        let samples: Vec<f32> = decoder
            .take(MAX_VOICE_PLAYBACK_SAMPLES)
            .map(|s| if s.is_finite() { s } else { 0.0 })
            .collect();
        if samples.is_empty() {
            let err = anyhow!("Dữ liệu âm thanh không chứa mẫu giải mã được");
            self.record_playback_error(msg_id, err.to_string());
            return Err(err);
        }

        let frames = samples.len() / usize::from(channels.max(1));
        let exact_secs = (frames as f64 / f64::from(sample_rate.max(1))) as f32;
        let duration_secs = if exact_secs > 0.0 && exact_secs.is_finite() {
            exact_secs
        } else {
            decoded_dur.unwrap_or_else(|| fallback_duration_secs.max(0.0))
        };

        if let Some(prev) = self.voice_player.take() {
            prev.stop();
        }

        let Some(device_sink) = self.ensure_sink() else {
            let err_msg = "Không tìm thấy thiết bị phát âm thanh".to_string();
            self.record_playback_error(msg_id, err_msg.clone());
            return Err(anyhow!(err_msg));
        };

        let speed_bits = Arc::new(AtomicU32::new(speed.to_bits()));
        let current_source_frame = Arc::new(AtomicU64::new(0));
        let samples = Arc::new(samples);
        let stretched = TimeStretchSource::from_arc(
            Arc::clone(&samples),
            sample_rate,
            channels,
            Arc::clone(&speed_bits),
            Arc::clone(&current_source_frame),
        );

        let player = Player::connect_new(device_sink.mixer());
        player.append(stretched);

        self.voice_player = Some(player);
        self.active_track = Some(ActiveVoiceTrack {
            samples,
            current_source_frame,
            speed_bits,
            sample_rate,
            channels,
            duration_secs,
        });

        if let Ok(mut snap) = self.snapshot.lock() {
            snap.msg_id = Some(msg_id);
            snap.thread_key = thread_key;
            snap.sender_label = sender_label;
            snap.is_playing = true;
            snap.is_paused = false;
            snap.position_secs = 0.0;
            snap.duration_secs = duration_secs;
            snap.speed = speed;
            snap.last_error = None;
            snap.last_completed_msg_id = None;
        }
        Ok(())
    }

    fn append_to_chime_player<S: Source<Item = f32> + Send + 'static>(&mut self, source: S) -> bool {
        let needs_reopen = self.device_sink.is_none() || self.take_reopen_needed();
        let should_replace = needs_reopen
            || self
                .chime_player
                .as_ref()
                .is_none_or(|existing| existing.len() > 2);
        if should_replace {
            if let Some(prev) = self.chime_player.take() {
                prev.stop();
            }
            let Some(device_sink) = self.ensure_sink() else {
                return false;
            };
            self.chime_player = Some(Player::connect_new(device_sink.mixer()));
        }
        if let Some(player) = &self.chime_player {
            player.append(source);
            true
        } else {
            false
        }
    }

    fn play_chime(&mut self, tone: NotificationTone, volume: f32) -> bool {
        let clean_volume = clamp_volume(volume);
        if clean_volume <= 0.001 {
            return false;
        }
        self.append_to_chime_player(build_notification_chime_with(tone, clean_volume))
    }

    fn play_speaker_test_tone(&mut self, volume: f32) -> bool {
        let effective_volume = normalize_speaker_test_volume(volume);
        if effective_volume <= 0.001 {
            return false;
        }
        self.append_to_chime_player(build_speaker_test_tone(effective_volume))
    }

    fn pause_voice_for_call(&mut self) {
        if let Some(voice) = &self.voice_player
            && !voice.is_paused()
        {
            voice.pause();
            if let Ok(mut snap) = self.snapshot.lock() {
                snap.is_paused = true;
                snap.is_playing = false;
            }
            self.state_notify.notify_one();
        }
    }

    fn start_ringtone(&mut self, volume: f32) {
        let clean_vol = clamp_volume(volume);
        if clean_vol <= 0.001 {
            self.stop_ringtone();
            return;
        }
        self.stop_ringback();
        self.pause_voice_for_call();
        let already_ringing_same_volume = self
            .ringtone_player
            .as_ref()
            .is_some_and(|player| !player.empty())
            && self
                .ringtone_volume
                .is_some_and(|active_vol| (active_vol - clean_vol).abs() <= 0.001);
        if already_ringing_same_volume {
            return;
        }

        if let Some(prev) = self.ringtone_player.take() {
            prev.stop();
        }
        let Some(device_sink) = self.ensure_sink() else {
            self.ringtone_volume = None;
            self.ringtone_started_at = None;
            return;
        };
        let player = Player::connect_new(device_sink.mixer());
        player.append(build_ringtone_burst(clean_vol));
        self.ringtone_player = Some(player);
        self.ringtone_volume = Some(clean_vol);
        self.ringtone_started_at = Some(Instant::now());
    }

    fn stop_ringtone(&mut self) {
        self.ringtone_volume = None;
        self.ringtone_started_at = None;
        if let Some(prev) = self.ringtone_player.take() {
            prev.stop();
        }
    }

    fn refill_ringtone(&mut self) {
        if self
            .ringtone_started_at
            .is_some_and(|t| t.elapsed() >= MAX_RINGTONE_DURATION)
        {
            self.stop_ringtone();
            return;
        }
        let Some(vol) = self.ringtone_volume else {
            return;
        };
        if vol <= 0.001 {
            self.stop_ringtone();
            return;
        }
        if let Some(player) = &self.ringtone_player {
            if player.empty() {
                player.append(build_ringtone_burst(vol));
            }
        } else if let Some(device_sink) = self.ensure_sink() {
            let player = Player::connect_new(device_sink.mixer());
            player.append(build_ringtone_burst(vol));
            self.ringtone_player = Some(player);
        }
    }

    fn start_ringback(&mut self, volume: f32) {
        let clean_vol = clamp_volume(volume);
        if clean_vol <= 0.001 {
            self.stop_ringback();
            return;
        }
        self.stop_ringtone();
        self.pause_voice_for_call();
        let already_ringback_same_volume = self
            .ringback_player
            .as_ref()
            .is_some_and(|player| !player.empty())
            && self
                .ringback_volume
                .is_some_and(|active_vol| (active_vol - clean_vol).abs() <= 0.001);
        if already_ringback_same_volume {
            return;
        }

        if let Some(prev) = self.ringback_player.take() {
            prev.stop();
        }
        let Some(device_sink) = self.ensure_sink() else {
            self.ringback_volume = None;
            self.ringback_started_at = None;
            return;
        };
        let player = Player::connect_new(device_sink.mixer());
        player.append(build_ringback_burst(clean_vol));
        self.ringback_player = Some(player);
        self.ringback_volume = Some(clean_vol);
        self.ringback_started_at = Some(Instant::now());
    }

    fn stop_ringback(&mut self) {
        self.ringback_volume = None;
        self.ringback_started_at = None;
        if let Some(prev) = self.ringback_player.take() {
            prev.stop();
        }
    }

    fn refill_ringback(&mut self) {
        if self
            .ringback_started_at
            .is_some_and(|t| t.elapsed() >= MAX_RINGBACK_DURATION)
        {
            self.stop_ringback();
            return;
        }
        let Some(vol) = self.ringback_volume else {
            return;
        };
        if vol <= 0.001 {
            self.stop_ringback();
            return;
        }
        if let Some(player) = &self.ringback_player {
            if player.empty() {
                player.append(build_ringback_burst(vol));
            }
        } else if let Some(device_sink) = self.ensure_sink() {
            let player = Player::connect_new(device_sink.mixer());
            player.append(build_ringback_burst(vol));
            self.ringback_player = Some(player);
        }
    }

    fn start_voip_playback(
        &mut self,
        queue: Arc<Mutex<VecDeque<f32>>>,
        sample_rate: u32,
        channels: u16,
        muted: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        echo_ref: Option<Arc<Mutex<VecDeque<f32>>>>,
    ) {
        if let Some(prev) = self.voip_player.take() {
            prev.stop();
        }
        if let Some(prev_active) = self.active_voip.take()
            && !Arc::ptr_eq(&prev_active.stopped, &stopped)
        {
            prev_active.stopped.store(true, Ordering::Release);
            if let Ok(mut q) = prev_active.queue.lock() {
                q.clear();
            }
        }
        self.pause_voice_for_call();
        if stopped.load(Ordering::Acquire) {
            return;
        }
        let active = ActiveVoipPlayback {
            queue: Arc::clone(&queue),
            sample_rate,
            channels,
            muted: Arc::clone(&muted),
            stopped: Arc::clone(&stopped),
            echo_ref: echo_ref.clone(),
        };
        self.active_voip = Some(active);
        if let Some(device_sink) = self.ensure_sink() {
            let source = VoipPcmSource::new(queue, sample_rate, channels, muted, stopped, echo_ref);
            let player = Player::connect_new(device_sink.mixer());
            player.append(source);
            self.voip_player = Some(player);
        }
    }

    fn stop_voip_playback(&mut self) {
        if let Some(active) = self.active_voip.take() {
            active.stopped.store(true, Ordering::Release);
            if let Ok(mut q) = active.queue.lock() {
                q.clear();
            }
        }
        if let Some(prev) = self.voip_player.take() {
            prev.stop();
        }
    }

    fn push_loopback_pcm(&mut self, mut samples: Vec<f32>, sample_rate: u32, channels: u16) {
        if samples.is_empty() {
            return;
        }
        let Some(ch) = ChannelCount::new(channels) else {
            return;
        };
        let Some(rate) = SampleRate::new(sample_rate) else {
            return;
        };
        for sample in &mut samples {
            if sample.is_finite() {
                *sample = sample.clamp(-1.0, 1.0);
            } else {
                *sample = 0.0;
            }
        }

        let needs_reopen = self.device_sink.is_none() || self.take_reopen_needed();
        let queue_overrun = self
            .loopback_player
            .as_ref()
            .is_none_or(|player| player.len() > 6);
        if needs_reopen || queue_overrun {
            if let Some(prev) = self.loopback_player.take() {
                prev.stop();
            }
            let Some(device_sink) = self.ensure_sink() else {
                return;
            };
            self.loopback_player = Some(Player::connect_new(device_sink.mixer()));
        }
        if let Some(player) = &self.loopback_player {
            player.append(SamplesBuffer::new(ch, rate, samples));
        }
    }

    fn stop_loopback(&mut self) {
        if let Some(prev) = self.loopback_player.take() {
            prev.stop();
        }
    }

    fn sync_snapshot(&mut self) {
        let finished = self
            .voice_player
            .as_ref()
            .is_some_and(Player::empty);

        if finished {
            self.voice_player = None;
            self.active_track = None;
            if let Ok(mut snap) = self.snapshot.lock() {
                let completed = if snap.last_error.is_none() {
                    snap.msg_id.take()
                } else {
                    None
                };
                snap.clear_track();
                snap.last_completed_msg_id = completed;
            }
            self.state_notify.notify_one();
            return;
        }

        if let (Some(player), Some(track)) = (&self.voice_player, &self.active_track) {
            let paused = player.is_paused();
            let playing = !paused;
            let pos = track.current_position_secs();
            let mut changed = false;
            if let Ok(mut snap) = self.snapshot.lock()
                && (snap.is_paused != paused
                    || snap.is_playing != playing
                    || (snap.position_secs - pos).abs() > f32::EPSILON)
            {
                snap.is_paused = paused;
                snap.is_playing = playing;
                snap.position_secs = pos;
                changed = true;
            }
            if changed {
                self.state_notify.notify_one();
            }
        }
    }
}

#[cfg(windows)]
mod win_audio_notify {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE};
    use windows::Win32::Media::Audio::{
        DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
        IMMNotificationClient_Impl, MMDeviceEnumerator, eAll, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::core::{PCWSTR, Result as WinResult, implement};

    #[implement(IMMNotificationClient)]
    struct AudioEndpointNotifier {
        device_changed: Arc<AtomicBool>,
    }

    impl IMMNotificationClient_Impl for AudioEndpointNotifier_Impl {
        fn OnDeviceStateChanged(
            &self,
            _pwstrdeviceid: &PCWSTR,
            _dwnewstate: DEVICE_STATE,
        ) -> WinResult<()> {
            self.device_changed.store(true, Ordering::Release);
            Ok(())
        }

        fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> WinResult<()> {
            Ok(())
        }

        fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> WinResult<()> {
            self.device_changed.store(true, Ordering::Release);
            Ok(())
        }

        fn OnDefaultDeviceChanged(
            &self,
            flow: EDataFlow,
            _role: ERole,
            _pwstrdefaultdeviceid: &PCWSTR,
        ) -> WinResult<()> {
            if flow == eRender || flow == eAll {
                self.device_changed.store(true, Ordering::Release);
            }
            Ok(())
        }

        fn OnPropertyValueChanged(
            &self,
            _pwstrdeviceid: &PCWSTR,
            _key: &PROPERTYKEY,
        ) -> WinResult<()> {
            Ok(())
        }
    }

    pub(super) struct WindowsAudioNotifierGuard {
        enumerator: IMMDeviceEnumerator,
        client: IMMNotificationClient,
        should_uninit_com: bool,
    }

    impl WindowsAudioNotifierGuard {
        pub(super) fn register(device_changed: Arc<AtomicBool>) -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit_com = hr.is_ok();
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return None;
            }

            let enumerator: IMMDeviceEnumerator =
                match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                    Ok(e) => e,
                    Err(_) => {
                        if should_uninit_com {
                            unsafe { CoUninitialize() };
                        }
                        return None;
                    }
                };

            let client: IMMNotificationClient = AudioEndpointNotifier { device_changed }.into();
            if unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.is_err() {
                if should_uninit_com {
                    unsafe { CoUninitialize() };
                }
                return None;
            }

            Some(Self {
                enumerator,
                client,
                should_uninit_com,
            })
        }
    }

    impl Drop for WindowsAudioNotifierGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = self
                    .enumerator
                    .UnregisterEndpointNotificationCallback(&self.client);
                if self.should_uninit_com {
                    CoUninitialize();
                }
            }
        }
    }
}

fn audio_worker_loop(
    cmd_rx: mpsc::Receiver<AudioCmd>,
    snapshot: Arc<Mutex<AudioPlaybackSnapshot>>,
    state_notify: Arc<tokio::sync::Notify>,
) {
    let sink_error = Arc::new(AtomicBool::new(false));
    let device_changed = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    let _notifier_guard = win_audio_notify::WindowsAudioNotifierGuard::register(Arc::clone(&device_changed));

    let mut state = WorkerState {
        device_sink: None,
        voice_player: None,
        chime_player: None,
        ringtone_player: None,
        ringtone_volume: None,
        ringtone_started_at: None,
        ringback_player: None,
        ringback_volume: None,
        ringback_started_at: None,
        voip_player: None,
        active_voip: None,
        loopback_player: None,
        active_track: None,
        snapshot,
        selected_output_device_id: None,
        sink_error,
        device_changed,
        state_notify,
    };
    let mut idle_since: Option<Instant> = None;

    loop {
        let recv_res = if state.has_active_audio() {
            idle_since = None;
            cmd_rx
                .recv_timeout(Duration::from_millis(40))
                .map(Some)
                .or_else(|err| match err {
                    mpsc::RecvTimeoutError::Timeout => Ok(None),
                    mpsc::RecvTimeoutError::Disconnected => Err(()),
                })
        } else if state.device_sink.is_some() {
            let since = *idle_since.get_or_insert_with(Instant::now);
            let elapsed = since.elapsed();
            if elapsed >= IDLE_OUTPUT_RELEASE_TIMEOUT {
                state.release_idle_output();
                idle_since = None;
                continue;
            }
            let remaining = IDLE_OUTPUT_RELEASE_TIMEOUT.saturating_sub(elapsed);
            cmd_rx
                .recv_timeout(remaining)
                .map(Some)
                .or_else(|err| match err {
                    mpsc::RecvTimeoutError::Timeout => Ok(None),
                    mpsc::RecvTimeoutError::Disconnected => Err(()),
                })
        } else {
            idle_since = None;
            cmd_rx.recv().map(Some).map_err(|_| ())
        };

        match recv_res {
            Ok(Some(cmd)) => {
                if !state.handle_cmd(cmd) {
                    break;
                }
                while let Ok(next_cmd) = cmd_rx.try_recv() {
                    if !state.handle_cmd(next_cmd) {
                        return;
                    }
                }
            }
            Ok(None) => {}
            Err(()) => break,
        }

        if state.take_reopen_needed() {
            if state.has_active_audio() {
                state.reopen_output_device();
            } else {
                state.release_idle_output();
                idle_since = None;
            }
        } else {
            state.sync_snapshot();
            state.refill_ringtone();
            state.refill_ringback();
            state.drop_finished_players();
        }

        if state.has_active_audio() {
            idle_since = None;
        } else if state.device_sink.is_some() {
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= IDLE_OUTPUT_RELEASE_TIMEOUT {
                state.release_idle_output();
                idle_since = None;
            }
        } else {
            idle_since = None;
        }
    }
}

pub enum DecodedVoiceSource {
    Rodio(Decoder<Cursor<Vec<u8>>>),
    Samples(SamplesBuffer),
}

impl Iterator for DecodedVoiceSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Rodio(dec) => dec.next(),
            Self::Samples(buf) => buf.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Rodio(dec) => dec.size_hint(),
            Self::Samples(buf) => buf.size_hint(),
        }
    }
}

impl Source for DecodedVoiceSource {
    #[inline]
    fn current_span_len(&self) -> Option<usize> {
        match self {
            Self::Rodio(dec) => dec.current_span_len(),
            Self::Samples(buf) => buf.current_span_len(),
        }
    }

    #[inline]
    fn channels(&self) -> ChannelCount {
        match self {
            Self::Rodio(dec) => dec.channels(),
            Self::Samples(buf) => buf.channels(),
        }
    }

    #[inline]
    fn sample_rate(&self) -> SampleRate {
        match self {
            Self::Rodio(dec) => dec.sample_rate(),
            Self::Samples(buf) => buf.sample_rate(),
        }
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        match self {
            Self::Rodio(dec) => dec.total_duration(),
            Self::Samples(buf) => buf.total_duration(),
        }
    }

    fn try_seek(&mut self, pos: Duration) -> std::result::Result<(), rodio::source::SeekError> {
        match self {
            Self::Rodio(dec) => dec.try_seek(pos),
            Self::Samples(buf) => buf.try_seek(pos),
        }
    }
}

fn decode_mf_to_samples_buffer(bytes: &[u8], hint: &str) -> Result<SamplesBuffer> {
    let (samples, sr, channels) =
        crate::platform::media_win::decode_audio_via_media_foundation(bytes, hint)?;
    let ch = ChannelCount::new(channels)
        .ok_or_else(|| anyhow!("Số kênh âm thanh không hợp lệ: {channels}"))?;
    let rate = SampleRate::new(sr)
        .ok_or_else(|| anyhow!("Tần số lấy mẫu không hợp lệ: {sr}"))?;
    if samples.is_empty() {
        return Err(anyhow!("Dữ liệu mẫu âm thanh rỗng sau giải mã Media Foundation"));
    }
    Ok(SamplesBuffer::new(ch, rate, samples))
}

pub fn decode_voice_bytes(bytes: Vec<u8>) -> Result<DecodedVoiceSource> {
    if bytes.is_empty() {
        return Err(anyhow!("Dữ liệu âm thanh rỗng"));
    }

    let hint = detect_audio_extension_hint(&bytes);
    #[cfg(windows)]
    if let Some(h @ ("amr" | "aac" | "m4a")) = hint {
        if let Ok(buf) = decode_mf_to_samples_buffer(&bytes, h) {
            return Ok(DecodedVoiceSource::Samples(buf));
        }
        if h == "amr" {
            return Err(anyhow!("Không giải mã được tệp âm thanh AMR"));
        }
    }
    #[cfg(not(windows))]
    if hint == Some("amr") {
        return decode_mf_to_samples_buffer(&bytes, "amr")
            .map(DecodedVoiceSource::Samples)
            .context("Không giải mã được tệp âm thanh AMR");
    }

    let byte_len = bytes.len() as u64;
    if let Some(h) = hint
        && let Ok(dec) = Decoder::builder()
            .with_data(Cursor::new(bytes.clone()))
            .with_byte_len(byte_len)
            .with_seekable(true)
            .with_hint(h)
            .build()
    {
        return Ok(DecodedVoiceSource::Rodio(dec));
    }

    match Decoder::builder()
        .with_data(Cursor::new(bytes.clone()))
        .with_byte_len(byte_len)
        .with_seekable(true)
        .build()
    {
        Ok(dec) => Ok(DecodedVoiceSource::Rodio(dec)),
        Err(rodio_err) => {
            if matches!(hint, Some("aac" | "m4a" | "mp3") | None)
                && let Ok(buf) = decode_mf_to_samples_buffer(&bytes, hint.unwrap_or("bin"))
            {
                return Ok(DecodedVoiceSource::Samples(buf));
            }
            Err(rodio_err).context("Không giải mã được tệp âm thanh")
        }
    }
}

const MAX_WAVEFORM_SAMPLES: usize = 48_000 * 2 * 300;

pub fn extract_audio_waveform_peaks(bytes: &[u8], bars: usize) -> Option<Vec<f32>> {
    if bytes.is_empty() || bars == 0 {
        return None;
    }

    let hint = detect_audio_extension_hint(bytes);
    #[cfg(windows)]
    let samples: Vec<f32> = if let Some(h @ ("amr" | "aac" | "m4a")) = hint {
        match crate::platform::media_win::decode_audio_via_media_foundation(bytes, h) {
            Ok((mf_samples, _sr, _ch)) => mf_samples
                .into_iter()
                .take(MAX_WAVEFORM_SAMPLES)
                .map(|s| if s.is_finite() { s } else { 0.0 })
                .collect(),
            Err(_) if h == "amr" => return None,
            Err(_) => {
                let dec = Decoder::new(Cursor::new(bytes.to_vec())).ok()?;
                dec.take(MAX_WAVEFORM_SAMPLES)
                    .map(|s| if s.is_finite() { s } else { 0.0 })
                    .collect()
            }
        }
    } else {
        let rodio_samples = Decoder::new(Cursor::new(bytes.to_vec()))
            .ok()
            .map(|dec| {
                dec.take(MAX_WAVEFORM_SAMPLES)
                    .map(|s| if s.is_finite() { s } else { 0.0 })
                    .collect::<Vec<f32>>()
            })
            .filter(|v| !v.is_empty());

        match rodio_samples {
            Some(v) => v,
            None => decode_voice_bytes(bytes.to_vec())
                .ok()?
                .take(MAX_WAVEFORM_SAMPLES)
                .map(|s| if s.is_finite() { s } else { 0.0 })
                .collect(),
        }
    };
    #[cfg(not(windows))]
    let samples: Vec<f32> = if hint == Some("amr") {
        let (mf_samples, _sr, _ch) =
            crate::platform::media_win::decode_audio_via_media_foundation(bytes, "amr").ok()?;
        mf_samples
            .into_iter()
            .take(MAX_WAVEFORM_SAMPLES)
            .map(|s| if s.is_finite() { s } else { 0.0 })
            .collect()
    } else {
        let rodio_samples = Decoder::new(Cursor::new(bytes.to_vec()))
            .ok()
            .map(|dec| {
                dec.take(MAX_WAVEFORM_SAMPLES)
                    .map(|s| if s.is_finite() { s } else { 0.0 })
                    .collect::<Vec<f32>>()
            })
            .filter(|v| !v.is_empty());

        match rodio_samples {
            Some(v) => v,
            None => decode_voice_bytes(bytes.to_vec())
                .ok()?
                .take(MAX_WAVEFORM_SAMPLES)
                .map(|s| if s.is_finite() { s } else { 0.0 })
                .collect(),
        }
    };

    if samples.is_empty() {
        return None;
    }

    let total = samples.len();
    let mut rms = Vec::with_capacity(bars);
    for i in 0..bars {
        let start = (i * total) / bars;
        let end = (((i + 1) * total) / bars).max(start + 1).min(total);
        let safe_start = start.min(total - 1);
        let slice = &samples[safe_start..end];
        let sum_sq: f64 = slice
            .iter()
            .map(|&s| {
                let v = f64::from(s);
                v * v
            })
            .sum();
        let bucket_rms = (sum_sq / slice.len() as f64).sqrt() as f32;
        rms.push(bucket_rms);
    }

    let max_rms = rms.iter().copied().fold(0.0_f32, f32::max);
    if max_rms <= 1e-6 {
        return Some(vec![0.15_f32; bars]);
    }

    let peaks = rms
        .into_iter()
        .map(|v| (0.15 + 0.85 * (v / max_rms)).clamp(0.15, 1.0))
        .collect();
    Some(peaks)
}

fn detect_audio_extension_hint(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"#!AMR\n") || bytes.starts_with(b"#!AMR-WB\n") {
        return Some("amr");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some("m4a");
    }
    if bytes.starts_with(b"OggS") {
        return Some("ogg");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE" {
        return Some("wav");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("flac");
    }
    if bytes.starts_with(b"ID3") {
        return Some("mp3");
    }
    if bytes.starts_with(b"ADIF") {
        return Some("aac");
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF {
        let second = bytes[1];
        if (second & 0xF6) == 0xF0 {
            return Some("aac");
        }
        if (second & 0xE0) == 0xE0 {
            return Some("mp3");
        }
    }
    None
}

type ChimeNote = rodio::source::Amplify<FadeOut<FadeIn<TakeDuration<SineWave>>>>;

pub fn build_notification_chime() -> impl Source<Item = f32> + Send + 'static {
    build_notification_chime_with(NotificationTone::DefaultChime, 1.0)
}

pub fn build_notification_chime_with(
    tone: NotificationTone,
    volume: f32,
) -> impl Source<Item = f32> + Send + 'static {
    let vol = clamp_volume(volume);
    let notes: [ChimeNote; 2] = match tone {
        NotificationTone::DefaultChime => [
            SineWave::new(880.0)
                .take_duration(Duration::from_millis(85))
                .fade_in(Duration::from_millis(8))
                .fade_out(Duration::from_millis(45))
                .amplify(0.14 * vol),
            SineWave::new(1174.66)
                .take_duration(Duration::from_millis(185))
                .fade_in(Duration::from_millis(8))
                .fade_out(Duration::from_millis(120))
                .amplify(0.14 * vol),
        ],
        NotificationTone::SoftPop => [
            SineWave::new(523.25)
                .take_duration(Duration::from_millis(55))
                .fade_in(Duration::from_millis(6))
                .fade_out(Duration::from_millis(32))
                .amplify(0.16 * vol),
            SineWave::new(783.99)
                .take_duration(Duration::from_millis(115))
                .fade_in(Duration::from_millis(8))
                .fade_out(Duration::from_millis(75))
                .amplify(0.15 * vol),
        ],
        NotificationTone::BellDouble => [
            SineWave::new(1046.50)
                .take_duration(Duration::from_millis(100))
                .fade_in(Duration::from_millis(6))
                .fade_out(Duration::from_millis(65))
                .amplify(0.14 * vol),
            SineWave::new(1318.51)
                .take_duration(Duration::from_millis(180))
                .fade_in(Duration::from_millis(6))
                .fade_out(Duration::from_millis(125))
                .amplify(0.14 * vol),
        ],
    };
    from_iter(notes)
}

pub fn build_speaker_test_tone(volume: f32) -> impl Source<Item = f32> + Send + 'static {
    let vol = normalize_speaker_test_volume(volume);
    let notes: [ChimeNote; 2] = [
        SineWave::new(523.25)
            .take_duration(Duration::from_millis(180))
            .fade_in(Duration::from_millis(10))
            .fade_out(Duration::from_millis(10))
            .amplify(0.48 * vol),
        SineWave::new(659.25)
            .take_duration(Duration::from_millis(180))
            .fade_in(Duration::from_millis(10))
            .fade_out(Duration::from_millis(10))
            .amplify(0.48 * vol),
    ];
    from_iter(notes)
}

pub fn build_ringtone_burst(volume: f32) -> impl Source<Item = f32> + Send + 'static {
    let vol = clamp_volume(volume);
    let silence = |ms: u64| -> ChimeNote {
        SineWave::new(440.0)
            .take_duration(Duration::from_millis(ms))
            .fade_in(Duration::from_millis(1))
            .fade_out(Duration::from_millis(1))
            .amplify(0.0)
    };
    let tone = |freq: f32, ms: u64, fade_out_ms: u64| -> ChimeNote {
        SineWave::new(freq)
            .take_duration(Duration::from_millis(ms))
            .fade_in(Duration::from_millis(12))
            .fade_out(Duration::from_millis(fade_out_ms))
            .amplify(0.18 * vol)
    };
    let notes: [ChimeNote; 8] = [
        tone(659.25, 140, 20),
        silence(45),
        tone(880.0, 180, 35),
        silence(110),
        tone(659.25, 140, 20),
        silence(45),
        tone(880.0, 200, 50),
        silence(1040),
    ];
    from_iter(notes)
}

type RingbackSegment =
    rodio::source::Amplify<FadeOut<FadeIn<TakeDuration<Mix<SineWave, SineWave>>>>>;

pub fn build_ringback_burst(volume: f32) -> impl Source<Item = f32> + Send + 'static {
    let vol = clamp_volume(volume);
    let tone = SineWave::new(440.0).mix(SineWave::new(480.0))
        .take_duration(Duration::from_millis(1000))
        .fade_in(Duration::from_millis(25))
        .fade_out(Duration::from_millis(60))
        .amplify(0.08 * vol);
    let silence = SineWave::new(440.0).mix(SineWave::new(480.0))
        .take_duration(Duration::from_millis(2500))
        .fade_in(Duration::from_millis(1))
        .fade_out(Duration::from_millis(1))
        .amplify(0.0);
    let segments: [RingbackSegment; 2] = [tone, silence];
    from_iter(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthesize_test_wav(duration_ms: u32) -> Vec<u8> {
        let sample_rate = 8000u32;
        let num_samples = (sample_rate * duration_ms / 1000) as usize;
        let data_bytes = (num_samples * 2) as u32;
        let riff_size = 36 + data_bytes;

        let mut wav = Vec::with_capacity((44 + data_bytes) as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..num_samples {
            let phase = (i as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
            let sample = (phase.sin() * 8000.0) as i16;
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    #[test]
    fn chime_generates_bounded_finite_samples() {
        let chime = build_notification_chime();
        assert_eq!(chime.sample_rate().get(), 48_000);
        let samples: Vec<f32> = chime.collect();
        assert!(samples.len() > 10_000);
        assert!(samples.len() < 20_000);
        let peak = samples.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(peak > 0.05 && peak <= 0.16, "unexpected peak: {peak}");
        assert!(samples[0].abs() < 0.01);
        assert!(samples[samples.len() - 1].abs() < 0.01);
    }

    #[test]
    fn snapshot_and_speed_controls_work_without_panicking() {
        let engine = AudioEngine::new();
        let initial = engine.snapshot();
        assert!(initial.msg_id.is_none());
        assert!(!initial.is_playing);
        assert!(!initial.is_paused);
        assert_eq!(initial.speed, 1.0);

        engine.set_speed(1.5);
        assert!((engine.snapshot().speed - 1.5).abs() < f32::EPSILON);

        engine.set_speed(10.0);
        assert!((engine.snapshot().speed - 3.0).abs() < f32::EPSILON);

        engine.stop();
        assert!(!engine.snapshot().is_playing);

        engine.play_notification_chime();
        engine.play_notification_chime_preview();
    }

    #[test]
    fn detect_audio_extension_hint_recognizes_amr_and_containers() {
        assert_eq!(detect_audio_extension_hint(b"#!AMR\n\x3c\x01"), Some("amr"));
        assert_eq!(detect_audio_extension_hint(b"#!AMR-WB\n\x04\x00"), Some("amr"));
        assert_eq!(detect_audio_extension_hint(b"\x00\x00\x00\x18ftypM4A "), Some("m4a"));
        assert_eq!(detect_audio_extension_hint(b"OggS\x00\x02"), Some("ogg"));
        assert_eq!(detect_audio_extension_hint(b"RIFF\x24\x00\x00\x00WAVE"), Some("wav"));
        assert_eq!(detect_audio_extension_hint(b"fLaC\x00\x00\x00\x22"), Some("flac"));
        assert_eq!(detect_audio_extension_hint(b"ID3\x04\x00"), Some("mp3"));
        assert_eq!(detect_audio_extension_hint(b"ADIF\x00"), Some("aac"));
        assert_eq!(detect_audio_extension_hint(&[0xFF, 0xF1, 0x50, 0x80]), Some("aac"));
        assert_eq!(detect_audio_extension_hint(&[0xFF, 0xFB, 0x90, 0x00]), Some("mp3"));
        assert_eq!(detect_audio_extension_hint(b"unknown"), None);
    }

    #[test]
    fn decodes_in_memory_wav_voice_bytes() {
        let wav = synthesize_test_wav(250);
        let decoder = decode_voice_bytes(wav).expect("in-memory WAV should decode");
        let dur = decoder.total_duration().expect("WAV duration");
        assert!((dur.as_secs_f32() - 0.25).abs() < 0.02);
    }

    fn synthesize_modulated_wav(amplitudes: &[f32], bucket_ms: u32) -> Vec<u8> {
        let sample_rate = 8000u32;
        let samples_per_bucket = (sample_rate * bucket_ms / 1000) as usize;
        let total_samples = amplitudes.len() * samples_per_bucket;
        let data_bytes = (total_samples * 2) as u32;
        let riff_size = 36 + data_bytes;

        let mut wav = Vec::with_capacity((44 + data_bytes) as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());

        let mut sample_idx = 0usize;
        for &amp in amplitudes {
            for _ in 0..samples_per_bucket {
                let phase =
                    (sample_idx as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
                let sample = (phase.sin() * amp.clamp(0.0, 1.0) * 24_000.0) as i16;
                wav.extend_from_slice(&sample.to_le_bytes());
                sample_idx += 1;
            }
        }
        wav
    }

    #[test]
    fn extract_waveform_peaks_returns_exact_bars_and_valid_range() {
        let wav = synthesize_modulated_wav(&[0.1, 0.2, 0.9, 1.0, 0.4, 0.15, 0.8, 0.3], 50);
        let bars = 28;
        let peaks = extract_audio_waveform_peaks(&wav, bars).expect("WAV waveform should extract");
        assert_eq!(peaks.len(), bars);
        for &p in &peaks {
            assert!(
                (0.15..=1.0).contains(&p) && p.is_finite(),
                "peak out of [0.15..=1.0]: {p}"
            );
        }
        let max_peak = peaks.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            (max_peak - 1.0).abs() < 1e-4,
            "expected normalized peak at 1.0, got {max_peak}"
        );
        // Bucket around index 12 (0.9-1.0 amplitude) must exceed bucket 0 (0.1 amplitude).
        assert!(peaks[12] > peaks[0] + 0.3);
    }

    #[test]
    fn extract_waveform_peaks_handles_silent_and_invalid_inputs() {
        assert!(extract_audio_waveform_peaks(&[], 28).is_none());
        assert!(extract_audio_waveform_peaks(b"not-valid-audio", 28).is_none());

        let wav = synthesize_test_wav(100);
        assert!(extract_audio_waveform_peaks(&wav, 0).is_none());

        let silent = synthesize_modulated_wav(&[0.0, 0.0, 0.0, 0.0], 50);
        let silent_peaks =
            extract_audio_waveform_peaks(&silent, 16).expect("silent WAV should return baseline");
        assert_eq!(silent_peaks.len(), 16);
        assert!(silent_peaks.iter().all(|&p| (p - 0.15).abs() < 1e-6));
    }

    #[test]
    fn seek_fraction_targets_source_media_position_regardless_of_speed() {
        let wav = synthesize_test_wav(1000);
        let decoder = decode_voice_bytes(wav).expect("1s WAV should decode");
        let sample_rate = decoder.sample_rate().get();
        let channels = decoder.channels().get();
        let samples = Arc::new(decoder.collect::<Vec<f32>>());
        let speed_bits = Arc::new(AtomicU32::new(2.0_f32.to_bits()));
        let current_source_frame = Arc::new(AtomicU64::new(0));
        let stretched = TimeStretchSource::from_arc(
            Arc::clone(&samples),
            sample_rate,
            channels,
            Arc::clone(&speed_bits),
            Arc::clone(&current_source_frame),
        );

        let (player, mut output) = Player::new();
        player.append(stretched);

        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot {
            msg_id: Some("m_seek".to_string()),
            thread_key: Some(("u_1".to_string(), 0)),
            sender_label: "Minh".to_string(),
            is_playing: true,
            is_paused: false,
            position_secs: 0.0,
            duration_secs: 1.0,
            speed: 2.0,
            last_error: None,
            last_completed_msg_id: None,
        }));

        let mut worker = WorkerState {
            device_sink: None,
            voice_player: Some(player),
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: Some(ActiveVoiceTrack {
                samples,
                current_source_frame: Arc::clone(&current_source_frame),
                speed_bits,
                sample_rate,
                channels,
                duration_secs: 1.0,
            }),
            snapshot: Arc::clone(&snapshot),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        // Drive rodio's queue output on a background thread so periodic_access services try_seek.
        let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let pump = thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                let _ = output.next();
                thread::sleep(Duration::from_millis(1));
            }
        });

        assert!(worker.handle_cmd(AudioCmd::SeekFraction(0.5)));
        stop_flag.store(true, Ordering::Relaxed);
        let _ = pump.join();

        let snap = snapshot.lock().expect("snapshot lock");
        assert!(
            (snap.position_secs - 0.5).abs() < 0.05,
            "expected position ~0.5s, got {}",
            snap.position_secs
        );
        let frame = current_source_frame.load(Ordering::Relaxed);
        assert!(
            (3900..=5200).contains(&frame),
            "expected seek to ~4000 source frames (0.5s at 8kHz), got {frame}"
        );
    }

    #[test]
    fn snapshot_context_clears_on_stop_and_rejects_empty_audio() {
        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot {
            msg_id: Some("m_ctx".to_string()),
            thread_key: Some(("g_10".to_string(), 1)),
            sender_label: "Nhóm Dự Án".to_string(),
            is_playing: true,
            is_paused: false,
            position_secs: 1.5,
            duration_secs: 4.0,
            speed: 1.25,
            last_error: Some("old error".to_string()),
            last_completed_msg_id: Some("prev_done".to_string()),
        }));
        let (player, _output) = Player::new();
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: Some(player),
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::clone(&snapshot),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        assert!(worker.handle_cmd(AudioCmd::Stop));
        let snap = snapshot.lock().expect("snapshot lock");
        assert!(snap.msg_id.is_none());
        assert!(snap.thread_key.is_none());
        assert!(snap.sender_label.is_empty());
        assert!(!snap.is_playing);
        assert!(!snap.is_paused);
        assert_eq!(snap.position_secs, 0.0);
        assert_eq!(snap.duration_secs, 0.0);
        assert!((snap.speed - 1.25).abs() < f32::EPSILON);
        assert!(snap.last_error.is_none());
        assert!(snap.last_completed_msg_id.is_none());
        drop(snap);

        let engine = AudioEngine::new();
        assert!(
            engine
                .play_voice_with_context(
                    "m_empty".to_string(),
                    Vec::new(),
                    1.0,
                    2.0,
                    Some(("u_7".to_string(), 0)),
                    "An".to_string(),
                )
                .is_err()
        );
        let err_snap = engine.snapshot();
        assert_eq!(err_snap.msg_id.as_deref(), Some("m_empty"));
        assert!(err_snap.thread_key.is_none());
        assert!(err_snap.sender_label.is_empty());
        assert!(!err_snap.is_playing);
        assert!(err_snap.last_error.is_some());
        assert!(err_snap.last_completed_msg_id.is_none());

        engine.toggle_pause();
        assert!(!engine.snapshot().is_playing);
        assert!(!engine.snapshot().is_paused);

        engine.stop();
        let cleared = engine.snapshot();
        assert!(cleared.msg_id.is_none());
        assert!(cleared.last_error.is_none());
        assert!(cleared.last_completed_msg_id.is_none());

        engine.play_preview_bytes("preview_invalid".to_string(), b"bad-bytes".to_vec());
        let preview_err = engine.snapshot();
        assert_eq!(preview_err.msg_id.as_deref(), Some("preview_invalid"));
        assert!(preview_err.last_error.is_some());

        let valid_wav = synthesize_test_wav(2000);
        engine.play_preview_bytes("preview_ok".to_string(), valid_wav);
        let preview_ok = engine.snapshot();
        assert_eq!(preview_ok.msg_id.as_deref(), Some("preview_ok"));
        if preview_ok.is_playing {
            assert!(preview_ok.last_error.is_none());
            assert!(preview_ok.duration_secs > 0.1);
            engine.toggle_pause();
            assert!(engine.snapshot().is_paused);
            engine.toggle_pause();
            assert!(engine.snapshot().is_playing);
            engine.stop();
            assert!(engine.snapshot().msg_id.is_none());
        } else {
            assert!(preview_ok.last_error.is_some());
        }
    }

    fn goertzel_power(samples: &[f32], sample_rate: u32, freq_hz: f32) -> f64 {
        let omega = f64::from(TAU) * f64::from(freq_hz) / f64::from(sample_rate);
        let coeff = 2.0 * omega.cos();
        let mut q1 = 0.0_f64;
        let mut q2 = 0.0_f64;
        for &s in samples {
            let q0 = coeff * q1 - q2 + f64::from(s);
            q2 = q1;
            q1 = q0;
        }
        q1 * q1 + q2 * q2 - q1 * q2 * coeff
    }

    #[test]
    fn wsola_time_stretch_shrinks_duration_proportionally_and_preserves_pitch() {
        let sr = 16_000u32;
        let num_frames = 16_000usize; // 1.0s at 16 kHz
        let input: Vec<f32> = (0..num_frames)
            .map(|i| ((i as f32 / sr as f32) * 440.0 * TAU).sin() * 0.7)
            .collect();

        for (speed, expected_ratio) in [(1.0_f32, 1.0_f64), (1.25, 0.8), (1.5, 1.0 / 1.5), (2.0, 0.5)] {
            let speed_bits = Arc::new(AtomicU32::new(speed.to_bits()));
            let cur_frame = Arc::new(AtomicU64::new(0));
            let stretched = TimeStretchSource::new(
                input.clone(),
                sr,
                1,
                speed_bits,
                cur_frame,
            );
            let out: Vec<f32> = stretched.collect();
            let ratio = (out.len() as f64) / (num_frames as f64);
            assert!(
                (ratio - expected_ratio).abs() < 0.09,
                "speed {speed}x duration ratio {ratio:.3} not close to {expected_ratio:.3}"
            );

            // Inspect steady-state interior for pitch preservation: 440 Hz must dominate 880 Hz / 220 Hz.
            let skip = (out.len() / 5).min(1024);
            let slice = &out[skip..out.len().saturating_sub(skip)];
            let p_440 = goertzel_power(slice, sr, 440.0);
            let p_880 = goertzel_power(slice, sr, 880.0);
            let p_660 = goertzel_power(slice, sr, 660.0);
            let p_220 = goertzel_power(slice, sr, 220.0);
            assert!(
                p_440 > p_880 * 25.0 && p_440 > p_660 * 25.0 && p_440 > p_220 * 25.0,
                "speed {speed}x shifted pitch: p440={p_440:.1} p880={p_880:.1} p660={p_660:.1} p220={p_220:.1}"
            );
        }
    }

    #[test]
    fn notification_tones_and_natural_completion_snapshot_work_cleanly() {
        for tone in [
            NotificationTone::DefaultChime,
            NotificationTone::SoftPop,
            NotificationTone::BellDouble,
        ] {
            let samples: Vec<f32> = build_notification_chime_with(tone, 0.5).collect();
            assert!(!samples.is_empty());
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.1));
        }

        let (player, mut output) = Player::new();
        player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.1_f32; 40],
        ));
        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot {
            msg_id: Some("m_done".to_string()),
            is_playing: true,
            ..Default::default()
        }));
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: Some(player),
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::clone(&snapshot),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };
        while output.next().is_some() && !worker.voice_player.as_ref().is_some_and(Player::empty) {}
        worker.sync_snapshot();
        let done_snap = snapshot.lock().expect("snapshot lock");
        assert!(done_snap.msg_id.is_none());
        assert!(!done_snap.is_playing);
        assert_eq!(done_snap.last_completed_msg_id.as_deref(), Some("m_done"));
    }

    #[test]
    fn list_audio_output_devices_returns_deduplicated_parseable_ids() {
        let devices = list_audio_output_devices();
        let mut seen = HashSet::new();
        for (id_str, name) in devices {
            assert!(!id_str.trim().is_empty());
            assert!(!name.trim().is_empty());
            assert!(seen.insert(id_str.clone()), "duplicate device id: {id_str}");
            assert!(
                id_str.parse::<cpal::DeviceId>().is_ok(),
                "device id failed FromStr round-trip: {id_str}"
            );
        }
    }

    #[test]
    fn set_output_device_and_reopen_resets_flags_and_handles_missing_or_default_sink() {
        let engine = AudioEngine::new();
        engine.set_output_device(Some("   ".to_string()));
        engine.set_output_device(None);
        engine.reopen_output_device();

        let wav = synthesize_test_wav(500);
        let decoder = decode_voice_bytes(wav).expect("WAV should decode");
        let sample_rate = decoder.sample_rate().get();
        let channels = decoder.channels().get();
        let samples = Arc::new(decoder.collect::<Vec<f32>>());
        let speed_bits = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
        let current_source_frame = Arc::new(AtomicU64::new(1600));
        let stretched = TimeStretchSource::from_arc(
            Arc::clone(&samples),
            sample_rate,
            channels,
            Arc::clone(&speed_bits),
            Arc::clone(&current_source_frame),
        );
        let (player, _output) = Player::new();
        player.pause();
        player.append(stretched);

        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot {
            msg_id: Some("m_reopen".to_string()),
            is_playing: false,
            is_paused: true,
            position_secs: 0.2,
            duration_secs: 0.5,
            speed: 1.0,
            ..Default::default()
        }));

        let sink_error = Arc::new(AtomicBool::new(true));
        let device_changed = Arc::new(AtomicBool::new(true));
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: Some(player),
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: Some(ActiveVoiceTrack {
                samples,
                current_source_frame: Arc::clone(&current_source_frame),
                speed_bits,
                sample_rate,
                channels,
                duration_secs: 0.5,
            }),
            snapshot: Arc::clone(&snapshot),
            selected_output_device_id: None,
            sink_error: Arc::clone(&sink_error),
            device_changed: Arc::clone(&device_changed),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        assert!(worker.take_reopen_needed());
        assert!(worker.handle_cmd(AudioCmd::SetOutputDevice(Some("  invalid:dev  ".to_string()))));
        assert_eq!(
            worker.selected_output_device_id.as_deref(),
            Some("invalid:dev")
        );
        assert!(!sink_error.load(Ordering::Acquire));
        assert!(!device_changed.load(Ordering::Acquire));

        let snap = snapshot.lock().expect("snapshot lock");
        assert_eq!(snap.msg_id.as_deref(), Some("m_reopen"));
        if worker.device_sink.is_some() {
            assert!(snap.is_paused);
            assert!(!snap.is_playing);
            assert!(snap.last_error.is_none());
            assert!((snap.position_secs - 0.2).abs() < 0.05);
        } else {
            assert!(!snap.is_playing);
            assert!(snap.last_error.is_some());
        }
        drop(snap);

        device_changed.store(true, Ordering::Release);
        assert!(worker.handle_cmd(AudioCmd::ReopenOutputDevice));
        assert!(!device_changed.load(Ordering::Acquire));
    }

    #[test]
    fn speaker_test_tone_and_loopback_commands_behave_cleanly() {
        let tone = build_speaker_test_tone(1.0);
        assert_eq!(tone.sample_rate().get(), 48_000);
        let samples: Vec<f32> = tone.collect();
        assert!(samples.len() > 16_000 && samples.len() < 19_000);
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.25));
        let peak = samples.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(peak > 0.1, "expected audible speaker test peak, got {peak}");
        assert!(samples[0].abs() < 0.01);
        assert!(samples[samples.len() - 1].abs() < 0.01);

        let _ = open_output_sink(Some("invalid:device"), None);

        let engine = AudioEngine::new();
        engine.play_speaker_test_tone(0.8);
        engine.push_loopback_pcm(Vec::new(), 16_000, 1);
        engine.push_loopback_pcm(vec![0.05, -0.05, 0.1, -0.1], 16_000, 1);
        engine.stop_loopback();

        let (player, _output) = Player::new();
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: Some(player),
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };
        assert!(worker.handle_cmd(AudioCmd::StopLoopback));
        assert!(worker.loopback_player.is_none());
        assert!(worker.handle_cmd(AudioCmd::PlaySpeakerTestTone { volume: 0.0 }));
        assert!(worker.handle_cmd(AudioCmd::PushLoopbackPcm {
            samples: vec![0.2, -0.2, f32::NAN],
            sample_rate: 16_000,
            channels: 1,
        }));
        assert!(worker.handle_cmd(AudioCmd::StopLoopback));
        assert!(worker.loopback_player.is_none());
    }

    #[test]
    fn ringtone_burst_generates_bounded_dual_tone_with_clean_pause() {
        let burst = build_ringtone_burst(1.0);
        assert_eq!(burst.sample_rate().get(), 48_000);
        let samples: Vec<f32> = burst.collect();
        assert!(
            samples.len() > 88_000 && samples.len() < 94_000,
            "unexpected ringtone burst sample count: {}",
            samples.len()
        );
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.20));
        let peak = samples.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(peak > 0.10, "expected audible ringtone peak, got {peak}");
        assert!(samples[0].abs() < 0.01);
        assert!(samples[samples.len() - 1].abs() < 0.01);
        assert!(
            samples[samples.len() - 20_000..]
                .iter()
                .all(|&s| s == 0.0),
            "expected clean silent tail pause in ringtone burst"
        );

        let muted: Vec<f32> = build_ringtone_burst(0.0).collect();
        assert!(muted.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn ringtone_engine_start_restart_stop_and_drop_are_safe() {
        let engine = AudioEngine::new();
        engine.start_ringtone(0.6);
        engine.start_ringtone(0.6);
        engine.start_ringtone(0.3);
        engine.start_ringtone(f32::NAN);
        engine.start_ringtone(-0.5);
        engine.start_ringtone(0.8);
        engine.stop_ringtone();
        engine.stop_ringtone();
        engine.start_ringtone(0.5);
        drop(engine);
    }

    #[test]
    fn ringtone_worker_lifecycle_refills_stops_and_clears_on_shutdown() {
        let (player, mut output) = Player::new();
        player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.1_f32; 40],
        ));
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: None,
            ringtone_player: Some(player),
            ringtone_volume: Some(0.5),
            ringtone_started_at: Some(Instant::now()),
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        // Idempotent restart at matching volume preserves the active player.
        assert!(worker.handle_cmd(AudioCmd::StartRingtone { volume: 0.5 }));
        assert!(worker.ringtone_player.is_some());
        assert_eq!(worker.ringtone_volume, Some(0.5));
        assert!(worker.ringtone_started_at.is_some());

        // Drain the queued samples so player becomes empty, then verify refill appends a new burst.
        while output.next().is_some()
            && !worker.ringtone_player.as_ref().is_some_and(Player::empty)
        {}
        assert!(worker.ringtone_player.as_ref().is_some_and(Player::empty));
        worker.refill_ringtone();
        assert!(
            worker
                .ringtone_player
                .as_ref()
                .is_some_and(|p| !p.empty()),
            "expected refill_ringtone to schedule next burst while active"
        );

        // StopRingtone immediately stops and clears the ringtone player.
        assert!(worker.handle_cmd(AudioCmd::StopRingtone));
        assert!(worker.ringtone_player.is_none());
        assert!(worker.ringtone_volume.is_none());
        assert!(worker.ringtone_started_at.is_none());

        // Zero/muted volume clears any active ringtone cleanly.
        let (player2, _output2) = Player::new();
        worker.ringtone_player = Some(player2);
        worker.ringtone_volume = Some(0.7);
        worker.ringtone_started_at = Some(Instant::now());
        assert!(worker.handle_cmd(AudioCmd::StartRingtone { volume: 0.0 }));
        assert!(worker.ringtone_player.is_none());
        assert!(worker.ringtone_volume.is_none());
        assert!(worker.ringtone_started_at.is_none());

        // Shutdown stops and clears any active ringtone so it never lingers.
        let (player3, _output3) = Player::new();
        worker.ringtone_player = Some(player3);
        worker.ringtone_volume = Some(0.8);
        worker.ringtone_started_at = Some(Instant::now());
        assert!(!worker.handle_cmd(AudioCmd::Shutdown));
        assert!(worker.ringtone_player.is_none());
        assert!(worker.ringtone_volume.is_none());
        assert!(worker.ringtone_started_at.is_none());

        // Headless-safe start when no output device exists or default device is used.
        assert!(worker.handle_cmd(AudioCmd::StartRingtone { volume: 0.7 }));
        assert!(worker.handle_cmd(AudioCmd::StopRingtone));
        assert!(worker.ringtone_player.is_none());
        assert!(worker.ringtone_volume.is_none());
        assert!(worker.ringtone_started_at.is_none());
    }

    #[test]
    fn refill_ringtone_auto_stops_when_max_duration_exceeded() {
        let (player, _output) = Player::new();
        player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.1_f32; 400],
        ));
        let expired = Instant::now()
            .checked_sub(MAX_RINGTONE_DURATION + Duration::from_secs(1))
            .expect("system uptime should exceed MAX_RINGTONE_DURATION");
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: None,
            ringtone_player: Some(player),
            ringtone_volume: Some(0.5),
            ringtone_started_at: Some(expired),
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        worker.refill_ringtone();
        assert!(worker.ringtone_player.is_none());
        assert!(worker.ringtone_volume.is_none());
        assert!(worker.ringtone_started_at.is_none());
    }

    #[test]
    fn start_ringtone_pauses_active_voice_playback_and_updates_snapshot() {
        let (voice_player, _voice_output) = Player::new();
        voice_player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.1_f32; 800],
        ));
        assert!(!voice_player.is_paused());

        let snapshot = Arc::new(Mutex::new(AudioPlaybackSnapshot {
            msg_id: Some("m_voice".to_string()),
            is_playing: true,
            is_paused: false,
            ..Default::default()
        }));

        let mut worker = WorkerState {
            device_sink: None,
            voice_player: Some(voice_player),
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::clone(&snapshot),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        assert!(worker.handle_cmd(AudioCmd::StartRingtone { volume: 0.6 }));
        assert!(worker.voice_player.as_ref().is_some_and(Player::is_paused));

        let snap = snapshot.lock().expect("snapshot lock");
        assert!(snap.is_paused);
        assert!(!snap.is_playing);
        assert_eq!(snap.msg_id.as_deref(), Some("m_voice"));
        drop(snap);

        if worker.device_sink.is_some() {
            assert!(worker.ringtone_player.is_some());
            assert_eq!(worker.ringtone_volume, Some(0.6));
            assert!(worker.ringtone_started_at.is_some());
        } else {
            assert!(worker.ringtone_player.is_none());
            assert!(worker.ringtone_volume.is_none());
            assert!(worker.ringtone_started_at.is_none());
        }

        worker.stop_ringtone();
        assert!(worker.ringtone_started_at.is_none());
    }

    #[test]
    fn speaker_test_volume_and_muted_chimes_respect_mute_threshold() {
        assert_eq!(normalize_speaker_test_volume(0.0), 0.0);
        assert_eq!(normalize_speaker_test_volume(-0.2), 0.0);
        assert_eq!(normalize_speaker_test_volume(0.0005), 0.0);
        assert!((normalize_speaker_test_volume(0.1) - 0.25).abs() < f32::EPSILON);
        assert!((normalize_speaker_test_volume(0.65) - 0.65).abs() < f32::EPSILON);
        assert!((normalize_speaker_test_volume(f32::NAN) - 1.0).abs() < f32::EPSILON);

        let engine = AudioEngine::new();
        assert!(!engine.play_notification_chime_with(NotificationTone::DefaultChime, 0.0));
        assert!(!engine.play_speaker_test_tone(0.0));
        assert!(engine.play_speaker_test_tone(0.1));

        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };
        assert!(!worker.play_chime(NotificationTone::SoftPop, 0.0));
        assert!(!worker.play_speaker_test_tone(0.0009));
    }

    #[test]
    fn lazy_sink_release_idle_output_and_state_notify_work_cleanly() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let engine = AudioEngine::new();
            let notify = engine.state_notify();
            assert!(Arc::ptr_eq(&notify, &engine.state_notify()));

            let fut = notify.notified();
            tokio::pin!(fut);
            assert!(!fut.as_mut().enable());

            engine.set_speed(1.5);
            tokio::time::timeout(Duration::from_secs(1), fut)
                .await
                .expect("state_notify must wake after playback control command");

            engine.release_idle_output();
            engine.stop();
            let snap = engine.snapshot();
            assert!(!snap.is_playing);
            assert!((snap.speed - 1.5).abs() < f32::EPSILON);
        });

        let (empty_chime, _chime_out) = Player::new();
        let notify = Arc::new(tokio::sync::Notify::new());
        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: Some(empty_chime),
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(true)),
            device_changed: Arc::new(AtomicBool::new(true)),
            state_notify: Arc::clone(&notify),
        };
        assert!(!worker.has_active_audio());
        assert!(worker.handle_cmd(AudioCmd::ReleaseIdleOutput));
        assert!(worker.chime_player.is_none());
        assert!(worker.device_sink.is_none());
        assert!(!worker.sink_error.load(Ordering::Acquire));
        assert!(!worker.device_changed.load(Ordering::Acquire));

        let (voice_player, mut voice_out) = Player::new();
        voice_player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.1_f32; 40],
        ));
        worker.voice_player = Some(voice_player);
        assert!(worker.has_active_audio());
        assert!(worker.handle_cmd(AudioCmd::ReleaseIdleOutput));
        assert!(worker.voice_player.is_some());

        while voice_out.next().is_some()
            && !worker.voice_player.as_ref().is_some_and(Player::empty)
        {}
        let fut_done = notify.notified();
        tokio::pin!(fut_done);
        assert!(!fut_done.as_mut().enable());
        worker.sync_snapshot();
        assert!(fut_done.as_mut().enable());
        assert!(!worker.has_active_audio());
    }

    #[test]
    fn voip_pcm_source_streams_caps_latency_mutes_ramps_underrun_and_records_echo_ref() {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let muted = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let echo_ref = Arc::new(Mutex::new(VecDeque::new()));

        let mut src = VoipPcmSource::new(
            Arc::clone(&queue),
            16_000,
            2,
            Arc::clone(&muted),
            Arc::clone(&stopped),
            Some(Arc::clone(&echo_ref)),
        );
        assert_eq!(src.sample_rate().get(), 16_000);
        assert_eq!(src.channels().get(), 2);
        assert!(src.total_duration().is_none());

        // 1. Streaming + stereo-to-mono echo_ref downmixing ((L+R)*0.5).
        {
            let mut q = queue.lock().expect("queue lock");
            q.extend([0.6_f32, 0.2_f32, -0.4_f32, -0.8_f32]);
        }
        let played: Vec<f32> = (&mut src).take(4).collect();
        assert_eq!(played, vec![0.6, 0.2, -0.4, -0.8]);
        assert!(queue.lock().expect("queue lock").is_empty());
        {
            let er = echo_ref.lock().expect("echo lock");
            let collected: Vec<f32> = er.iter().copied().collect();
            assert_eq!(collected.len(), 2);
            assert!((collected[0] - 0.4).abs() < 1e-6);
            assert!((collected[1] - (-0.6)).abs() < 1e-6);
        }

        // 2. Smooth fade-out ramp (0.95 decay) on buffer underrun from last sample.
        let ramp: Vec<f32> = (&mut src).take(4).collect();
        assert!((ramp[0] - (-0.4 * 0.95)).abs() < 1e-5);
        assert!((ramp[1] - (-0.8 * 0.95)).abs() < 1e-5);
        assert!((ramp[2] - (-0.4 * 0.95 * 0.95)).abs() < 1e-5);
        assert!((ramp[3] - (-0.8 * 0.95 * 0.95)).abs() < 1e-5);

        // 3. Mute zeroes output and echo_ref while still draining queued samples.
        {
            let mut q = queue.lock().expect("queue lock");
            q.extend([0.5_f32, 0.5_f32, 0.9_f32, 0.9_f32]);
        }
        muted.store(true, Ordering::Release);
        let muted_out: Vec<f32> = (&mut src).take(4).collect();
        assert_eq!(muted_out, vec![0.0, 0.0, 0.0, 0.0]);
        assert!(queue.lock().expect("queue lock").is_empty());
        {
            let er = echo_ref.lock().expect("echo lock");
            assert!(er.iter().rev().take(2).all(|&v| v == 0.0));
        }

        // 4. Latency cap trimming drops oldest samples above 160 ms.
        muted.store(false, Ordering::Release);
        let max_cap = compute_voip_queue_cap(16_000, 2); // 5120 samples
        assert_eq!(max_cap, 5120);
        {
            let mut q = queue.lock().expect("queue lock");
            for i in 0..(max_cap + 200) {
                q.push_back((i as f32) / 10_000.0);
            }
        }
        let first_after_trim = src.next().expect("trimmed sample");
        assert!((first_after_trim - (200.0 / 10_000.0)).abs() < 1e-5);
        let _ = src.next().expect("second channel of trimmed stereo frame");
        assert_eq!(queue.lock().expect("queue lock").len(), max_cap - 2);

        // 5. echo_ref bounds to sample_rate * 2 samples (32_000).
        {
            let mut er = echo_ref.lock().expect("echo lock");
            er.clear();
            er.extend(std::iter::repeat_n(0.1_f32, 32_000));
        }
        {
            let mut q = queue.lock().expect("queue lock");
            q.clear();
            q.extend([0.25_f32, 0.25_f32]);
        }
        let _ = (&mut src).take(2).collect::<Vec<_>>();
        {
            let er = echo_ref.lock().expect("echo lock");
            assert_eq!(er.len(), 32_000);
            assert!((er.back().copied().unwrap_or_default() - 0.25).abs() < 1e-6);
        }

        // 6. Stop terminates iterator cleanly.
        stopped.store(true, Ordering::Release);
        assert!(src.next().is_none());
    }

    #[test]
    fn ringback_burst_and_voip_engine_controls_behave_cleanly() {
        let burst = build_ringback_burst(1.0);
        assert_eq!(burst.sample_rate().get(), 48_000);
        let samples: Vec<f32> = burst.collect();
        // 1000 ms tone + 2500 ms silence = 3.5s @ 48 kHz (~168,000 samples).
        assert!(
            samples.len() > 165_000 && samples.len() < 171_000,
            "unexpected ringback sample count: {}",
            samples.len()
        );
        assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 0.18));
        assert!(samples[samples.len() - 40_000..].iter().all(|&s| s == 0.0));

        let engine = AudioEngine::new();
        let echo_ref = Arc::new(Mutex::new(VecDeque::new()));
        engine.start_ringback(0.6);
        engine.stop_ringback();
        engine.start_voip_playback(48_000, 1, Some(Arc::clone(&echo_ref)));
        engine.push_voip_pcm(&[0.25_f32; 960]);
        engine.set_voip_playback_muted(true);
        engine.push_voip_pcm(&[0.5_f32; 960]);
        engine.set_voip_playback_muted(false);
        engine.stop_voip_playback();

        let mut worker = WorkerState {
            device_sink: None,
            voice_player: None,
            chime_player: None,
            ringtone_player: None,
            ringtone_volume: None,
            ringtone_started_at: None,
            ringback_player: None,
            ringback_volume: None,
            ringback_started_at: None,
            voip_player: None,
            active_voip: None,
            loopback_player: None,
            active_track: None,
            snapshot: Arc::new(Mutex::new(AudioPlaybackSnapshot::default())),
            selected_output_device_id: None,
            sink_error: Arc::new(AtomicBool::new(false)),
            device_changed: Arc::new(AtomicBool::new(false)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
        };

        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let muted = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        assert!(worker.handle_cmd(AudioCmd::StartVoipPlayback {
            queue: Arc::clone(&queue),
            sample_rate: 48_000,
            channels: 1,
            muted: Arc::clone(&muted),
            stopped: Arc::clone(&stopped),
            echo_ref: None,
        }));
        assert!(worker.has_active_audio());
        assert!(worker.handle_cmd(AudioCmd::StopVoipPlayback));
        assert!(stopped.load(Ordering::Acquire));
        assert!(worker.active_voip.is_none());
        assert!(worker.voip_player.is_none());

        let (rb_player, mut rb_out) = Player::new();
        rb_player.append(SamplesBuffer::new(
            ChannelCount::new(1).unwrap(),
            SampleRate::new(8000).unwrap(),
            vec![0.05_f32; 40],
        ));
        worker.ringback_player = Some(rb_player);
        worker.ringback_volume = Some(0.5);
        worker.ringback_started_at = Some(Instant::now());
        while rb_out.next().is_some()
            && !worker.ringback_player.as_ref().is_some_and(Player::empty)
        {}
        worker.refill_ringback();
        assert!(worker.ringback_player.as_ref().is_some_and(|p| !p.empty()));
        assert!(worker.handle_cmd(AudioCmd::StopRingback));
        assert!(worker.ringback_player.is_none());
        assert!(worker.ringback_volume.is_none());
    }
}
