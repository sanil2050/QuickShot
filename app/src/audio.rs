use crate::protocol::{AUDIO_DEFAULT_SAMPLE_RATE, MIC_VOLUME_DEFAULT, MIC_VOLUME_MAX, MIC_VOLUME_MIN};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
    waveInUnprepareHeader, HWAVEIN, MIDI_WAVE_OPEN_TYPE, WAVEFORMATEX, WAVEHDR,
    WAVE_FORMAT_PCM, WAVE_MAPPER,
};

pub const SAMPLE_RATE: u32 = AUDIO_DEFAULT_SAMPLE_RATE; // 24 kHz
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const PACKET_MS: usize = 10; // opusPacketMilliseconds default = 10.0 ms
const CHUNK_BYTES: usize = (SAMPLE_RATE as usize * PACKET_MS / 1000) * (BITS_PER_SAMPLE as usize / 8); // 480 bytes
const NUM_BUFFERS: usize = 8;

pub struct MicService {
    active: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    level: Arc<AtomicU32>,  // f32 bits in 0.0..=1.0
    volume: Arc<AtomicU32>, // f32 bits in 0.0..=2.0
    status: Arc<Mutex<String>>,
    pcm_tx: Arc<Mutex<Option<SyncSender<Vec<u8>>>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MicService {
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            stop_signal: Arc::new(AtomicBool::new(false)),
            level: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            volume: Arc::new(AtomicU32::new(MIC_VOLUME_DEFAULT.to_bits())),
            status: Arc::new(Mutex::new("Mic off".to_string())),
            pcm_tx: Arc::new(Mutex::new(None)),
            handle: None,
        }
    }

    pub fn set_volume(&self, vol: f32) {
        let clamped = if vol.is_finite() {
            vol.clamp(MIC_VOLUME_MIN, MIC_VOLUME_MAX)
        } else {
            MIC_VOLUME_DEFAULT
        };
        self.volume.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    pub fn status(&self) -> String {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn set_pcm_sender(&self, sender: Option<SyncSender<Vec<u8>>>) {
        if let Ok(mut g) = self.pcm_tx.lock() {
            *g = sender;
        }
    }

    pub fn start(&mut self) {
        if self.active.load(Ordering::Relaxed) {
            return;
        }
        self.stop_signal.store(false, Ordering::SeqCst);
        self.active.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.status.lock() {
            *g = "Opening microphone…".to_string();
        }

        let active = Arc::clone(&self.active);
        let stop_signal = Arc::clone(&self.stop_signal);
        let level = Arc::clone(&self.level);
        let volume = Arc::clone(&self.volume);
        let status = Arc::clone(&self.status);
        let pcm_tx = Arc::clone(&self.pcm_tx);

        self.handle = thread::Builder::new()
            .name("skydive-mic".into())
            .spawn(move || {
                mic_loop(active, stop_signal, level, volume, status, pcm_tx);
            })
            .ok();
    }

    pub fn stop(&mut self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.active.store(false, Ordering::SeqCst);
        self.level.store(0.0f32.to_bits(), Ordering::Relaxed);
        if let Ok(mut g) = self.status.lock() {
            *g = "Mic off".to_string();
        }
    }
}

impl Drop for MicService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn mic_loop(
    active: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    volume: Arc<AtomicU32>,
    status: Arc<Mutex<String>>,
    pcm_tx: Arc<Mutex<Option<SyncSender<Vec<u8>>>>>,
) {
    unsafe {
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * (CHANNELS as u32) * (BITS_PER_SAMPLE as u32 / 8),
            nBlockAlign: CHANNELS * (BITS_PER_SAMPLE / 8),
            wBitsPerSample: BITS_PER_SAMPLE,
            cbSize: 0,
        };

        let mut hwi = HWAVEIN::default();
        let res = waveInOpen(
            Some(&mut hwi),
            WAVE_MAPPER,
            &fmt,
            0,
            0,
            MIDI_WAVE_OPEN_TYPE(0),
        );
        if res != 0 {
            active.store(false, Ordering::SeqCst);
            level.store(0.0f32.to_bits(), Ordering::Relaxed);
            if let Ok(mut g) = status.lock() {
                *g = "No microphone detected".to_string();
            }
            return;
        }

        let mut raw_bufs: Vec<Vec<u8>> = (0..NUM_BUFFERS).map(|_| vec![0u8; CHUNK_BYTES]).collect();
        let mut headers: Vec<WAVEHDR> = raw_bufs
            .iter_mut()
            .map(|b| WAVEHDR {
                lpData: windows::core::PSTR(b.as_mut_ptr()),
                dwBufferLength: b.len() as u32,
                ..Default::default()
            })
            .collect();

        for hdr in headers.iter_mut() {
            let _ = waveInPrepareHeader(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
            let _ = waveInAddBuffer(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }

        if waveInStart(hwi) != 0 {
            let _ = waveInClose(hwi);
            active.store(false, Ordering::SeqCst);
            if let Ok(mut g) = status.lock() {
                *g = "Failed to start microphone".to_string();
            }
            return;
        }

        if let Ok(mut g) = status.lock() {
            *g = "Listening (24 kHz PCM · 10 ms)".to_string();
        }

        const WHDR_DONE: u32 = 0x0000_0001;
        let mut smooth_rms = 0.0f32;

        while !stop_signal.load(Ordering::Relaxed) {
            let mut processed_any = false;
            let gain = f32::from_bits(volume.load(Ordering::Relaxed))
                .clamp(MIC_VOLUME_MIN, MIC_VOLUME_MAX);
            for i in 0..NUM_BUFFERS {
                if (headers[i].dwFlags & WHDR_DONE) != 0 {
                    processed_any = true;
                    let bytes_rec = headers[i].dwBytesRecorded as usize;
                    if bytes_rec >= 2 {
                        let slice = &raw_bufs[i][..bytes_rec.min(CHUNK_BYTES)];
                        let scaled = if (gain - 1.0).abs() > 0.001 {
                            scale_pcm16(slice, gain)
                        } else {
                            slice.to_vec()
                        };
                        let rms = compute_rms_pcm16(&scaled);
                        smooth_rms = smooth_rms * 0.55 + (rms * 4.5).clamp(0.0, 1.0) * 0.45;
                        level.store(smooth_rms.to_bits(), Ordering::Relaxed);

                        if let Ok(guard) = pcm_tx.lock() {
                            if let Some(tx) = guard.as_ref() {
                                let _ = tx.try_send(scaled);
                            }
                        }
                    }
                    headers[i].dwBytesRecorded = 0;
                    headers[i].dwFlags &= !WHDR_DONE;
                    let _ = waveInAddBuffer(
                        hwi,
                        &mut headers[i],
                        std::mem::size_of::<WAVEHDR>() as u32,
                    );
                }
            }
            if !processed_any {
                thread::sleep(Duration::from_millis(5));
            }
        }

        let _ = waveInReset(hwi);
        for hdr in headers.iter_mut() {
            let _ = waveInUnprepareHeader(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }
        let _ = waveInClose(hwi);
        active.store(false, Ordering::SeqCst);
        level.store(0.0f32.to_bits(), Ordering::Relaxed);
    }
}

fn scale_pcm16(bytes: &[u8], gain: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for chunk in bytes.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 * gain;
        let clamped = s.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&clamped.to_le_bytes());
    }
    out
}

fn compute_rms_pcm16(bytes: &[u8]) -> f32 {
    let sample_count = bytes.len() / 2;
    if sample_count == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for chunk in bytes.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum_sq += s * s;
    }
    (sum_sq / sample_count as f64).sqrt() as f32
}
