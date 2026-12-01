//! Telling the speakers' sound picked up again by the microphone (an echo) from you speaking. Without
//! headphones the microphone hears the speakers too, often as loud as you, and PipeWire's echo canceller (where
//! there is one) only takes some of it out.
//!
//! An echo is the speakers' sound a moment later, changed by the room: louder or quieter at each pitch, and
//! ringing on for a little while. So for each stretch the microphone hears, find how well the speakers' sound
//! just before can make it, in 16 bands of pitch, by gains of its own for each band. Nearly all of an echo can
//! be made that way; when you speak, your voice can't be, as the speakers never played it. Measured on a desktop
//! microphone a metre from its speakers: at most 38% of an echo was left over; with you speaking over the
//! speakers, at least 44% (as loud as them) to 77% (louder).
//!
//! Through PipeWire's echo canceller it's less clear-cut: it changes what's left of the echo unevenly, so up to
//! 70% of an echo can be left over (what it says is checked against what the speakers said, too), and by its
//! sound alone that can't be told from you saying something over the speakers. But an echo is about as loud each
//! time, relative to the speakers (measured: -1 to -18 dB, mostly -3 to -10), and you speaking into your
//! microphone makes it louder than that. So a stretch is an echo too if most of it could be the speakers' sound
//! (LOOSE) and it's no louder than the echoes so far on this call (LOUDER).
use std::sync::Arc;

use nalgebra::{DMatrix, DVector};
use rustfft::{Fft, FftPlanner, num_complex::Complex};

const RATE: usize = 16000;
const FRAME: usize = 320; // 20 ms
const BANDS: usize = 16; // of pitch, from 100 Hz to 8 kHz, each a fixed share of an octave
const LAGS: std::ops::RangeInclusive<i64> = -15..=25; // frames: the microphone hears the speakers 0.3 s before (the
// recordings start at slightly different moments) to 0.5 s after
const RINGS: [usize; 4] = [0, 2, 5, 10]; // frames: the speakers' sound now, and 40, 100 and 200 ms ago (a room rings on)
const RING: usize = 10; // the longest of them
const KEEP: usize = 120 * RATE / FRAME; // frames of the speakers' sound kept: two minutes
const LEFT_OVER: f64 = 0.42; // an echo: at most this share of the microphone's sound left over once the speakers' is
const LOOSE: f64 = 0.6; // or at most this much, if it's no louder than LOUDER dB above the echoes so far (their
const LOUDER: f64 = 4.0; // median), relative to the speakers
const ECHOES: (usize, usize) = (3, 50); // echoes needed before a stretch's loudness can be judged, and the most remembered
const PLAYING: f64 = 0.5; // and the speakers were playing for at least this share of it
const QUIET: f64 = 1e-4; // frame power (about -90 dB) below which the speakers aren't playing anything

type Bands = [f64; BANDS];

pub struct Echo {
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    band: Vec<Option<usize>>, // which band each pitch the FFT gives is in
    frames: Vec<Bands>,       // the speakers' sound, from frame `first`
    first: usize,
    leftover: Vec<u8>,
    gains: Vec<f64>, // dB: how loud the latest echoes were, relative to the speakers
}

impl Default for Echo {
    fn default() -> Self {
        let edges: Vec<f64> = (0..=BANDS).map(|i| 100.0 * 80f64.powf(i as f64 / BANDS as f64)).collect();
        let band = (0..=FRAME / 2)
            .map(|k| {
                let hz = (k * RATE / FRAME) as f64;
                (0..BANDS).find(|b| hz >= edges[*b] && hz < edges[b + 1])
            })
            .collect();
        let window = (0..FRAME)
            .map(|n| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / (FRAME - 1) as f64).cos())
            .collect();
        Self {
            fft: FftPlanner::new().plan_fft_forward(FRAME),
            window,
            band,
            frames: Vec::new(),
            first: 0,
            leftover: Vec::new(),
            gains: Vec::new(),
        }
    }
}

impl Echo {
    /// The power in each band of each 20 ms frame of samples.
    fn bands(&self, samples: &[f32]) -> Vec<Bands> {
        samples
            .chunks_exact(FRAME)
            .map(|frame| {
                let mut spectrum: Vec<Complex<f64>> =
                    frame.iter().zip(&self.window).map(|(x, w)| Complex::new(*x as f64 * w, 0.0)).collect();
                self.fft.process(&mut spectrum);
                let mut bands = [0.0; BANDS];
                for (k, band) in self.band.iter().enumerate() {
                    if let Some(band) = band {
                        bands[*band] += spectrum[k].norm_sqr();
                    }
                }
                bands
            })
            .collect()
    }

    /// More of the speakers' sound: bytes of 16-bit samples.
    pub fn played(&mut self, chunk: &[u8]) {
        self.leftover.extend_from_slice(chunk);
        let whole = self.leftover.len() / (2 * FRAME) * 2 * FRAME;
        let rest = self.leftover.split_off(whole);
        let samples: Vec<f32> = std::mem::replace(&mut self.leftover, rest)
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        let new = self.bands(&samples);
        self.frames.extend(new);
        if self.frames.len() > KEEP {
            let extra = self.frames.len() - KEEP;
            self.first += extra;
            self.frames.drain(..extra);
        }
    }

    /// Whether samples, heard by the microphone from start seconds, were the speakers.
    pub fn echo(&mut self, start: f64, samples: &[f32]) -> bool {
        let mic = self.bands(samples);
        let (a, n) = ((start * RATE as f64 / FRAME as f64).round_ties_even() as i64, mic.len() as i64);
        if n < 10 {
            return false;
        }
        let (first, frames) = (self.first as i64, &self.frames);
        let mut fits: Vec<Vec<Bands>> = Vec::new(); // the speakers' frames a - lag - RING .. a - lag + n, for each lag
        for lag in LAGS {
            let (lo, hi) = (a - lag - RING as i64 - first, a - lag + n - first);
            if 0 < hi && hi <= frames.len() as i64 && (lo >= 0 || first == 0) {
                // (before the recording began: silence)
                let mut fit = vec![[0.0; BANDS]; (-lo).max(0) as usize];
                fit.extend_from_slice(&frames[lo.max(0) as usize..hi as usize]);
                fits.push(fit);
            }
        }
        let playing = |fit: &Vec<Bands>| {
            fit[RING..].iter().filter(|frame| frame.iter().sum::<f64>() > QUIET).count() as f64 / (fit.len() - RING) as f64
        };
        if fits.is_empty() || fits.iter().map(playing).fold(0.0, f64::max) < PLAYING {
            return false;
        }
        let (mut left, mut best) = (f64::INFINITY, 0);
        for (i, fit) in fits.iter().enumerate() {
            let over = left_over(&mic, fit);
            if over < left {
                (left, best) = (over, i);
            }
        }
        let total = |frames: &[Bands]| frames.iter().flatten().sum::<f64>();
        let gain = 10.0 * (total(&mic).max(1e-12) / total(&fits[best][RING..]).max(1e-12)).log10();
        if left <= LEFT_OVER {
            self.gains.push(gain);
            let extra = self.gains.len().saturating_sub(ECHOES.1);
            self.gains.drain(..extra);
            return true;
        }
        left <= LOOSE && self.gains.len() >= ECHOES.0 && gain <= median(&self.gains) + LOUDER
    }
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 { sorted[middle] } else { (sorted[middle - 1] + sorted[middle]) / 2.0 }
}

/// The share of the microphone's sound that the speakers' (RING frames more, ending together) can't make: the
/// least squares fit of each band from the speakers' now and just before, by gains of 0 or more.
fn left_over(mic: &[Bands], speakers: &[Bands]) -> f64 {
    let n = mic.len();
    let total = match mic.iter().flatten().sum::<f64>() {
        0.0 => 1.0,
        total => total,
    };
    let mut rest = 0.0;
    for band in 0..BANDS {
        let made = DMatrix::from_fn(n, RINGS.len(), |i, k| speakers[speakers.len() - n - RINGS[k] + i][band]);
        let heard = DVector::from_fn(n, |i, _| mic[i][band]);
        let svd = made.clone().svd(true, true);
        let tiny = f64::EPSILON * n.max(RINGS.len()) as f64 * svd.singular_values.max(); // (as numpy's lstsq)
        let gains = svd.solve(&heard, tiny).map_or(DVector::zeros(RINGS.len()), |gains| gains.map(|g| g.max(0.0)));
        rest += (heard - made * gains).iter().map(|x| x.max(0.0)).sum::<f64>();
    }
    rest / total
}
