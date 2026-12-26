//! Key detection the way KeyFinder (Ibrahim Sha'ath) does it, so a key here
//! agrees with the one Mixxx shows for the same file.
//!
//! The method, from Sha'ath's published work: downmix to mono, low-pass and
//! decimate to a few kHz, take a Blackman-windowed FFT every quarter frame, map
//! the spectrum onto 72 constant-Q bands (six octaves from C1), average those
//! over the whole track, and pick the major or minor tone profile with the
//! highest cosine similarity. Anything short of a positive similarity is
//! silence, not a key.
//!
//! Written from the method and its published constants, not from the
//! library's GPL source; the numbers below are the method's parameters.

use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use std::f64::consts::PI;
use std::sync::Arc;

use crate::key::Key;

const SEMITONES: usize = 12;
const OCTAVES: usize = 6;
const BANDS: usize = SEMITONES * OCTAVES;
const FRAME: usize = 16384;
const HOP: usize = FRAME / 4;
const LPF_ORDER: usize = 160;
const LPF_DESIGN_SIZE: usize = 2048;
/// Band width as a fraction of a semitone's width.
const Q_STRETCH: f64 = 0.8;

/// The major tone profile, tonic first.
const MAJOR: [f64; SEMITONES] = [
    7.239_005_026_181_452,
    3.503_511_667_251_587,
    3.584_451_775_366_494,
    2.845_118_164_786_763,
    5.818_988_921_185_499,
    4.558_650_574_153_21,
    2.447_788_505_455_065,
    6.994_731_921_468_295,
    3.391_066_136_735_049,
    4.556_142_566_551_435,
    4.073_926_666_635_236,
    4.459_327_573_788_869,
];
const MINOR: [f64; SEMITONES] = [
    7.002_550_450_602_844,
    3.143_602_790_159_967,
    4.359_043_197_149_625,
    5.404_181_207_189_341,
    3.672_344_208_793_061,
    4.089_711_849_177_979,
    3.907_914_359_915_54,
    6.199_602_885_623_165,
    3.634_246_256_252_774,
    2.872_411_910_798_756,
    5.354_679_997_945_427,
    3.832_420_385_950_484,
];
const OCTAVE_WEIGHTS: [f64; OCTAVES] = [
    0.399_972_675_5,
    0.556_344_252_483_006_5,
    0.524_966_363_451_435_4,
    0.608_475_483_842_777_3,
    0.598_981_156_8,
    0.490_724_353_179_609_9,
];

/// Centre frequency of band `b`: C1 (32.703 Hz) upwards in equal-tempered
/// semitones, A4 = 440.
fn band_frequency(b: usize) -> f64 {
    440.0 * 2f64.powf((b as f64 - 45.0) / 12.0)
}

fn blackman(n: usize, len: usize) -> f64 {
    let x = n as f64 / (len - 1) as f64;
    0.42 - 0.5 * (2.0 * PI * x).cos() + 0.08 * (4.0 * PI * x).cos()
}

fn hamming(n: usize, len: usize) -> f64 {
    0.54 - 0.46 * (2.0 * PI * n as f64 / (len - 1) as f64).cos()
}

/// Windowed-sinc low-pass designed in the frequency domain: an ideal brick
/// wall, inverse-transformed, centred and Hamming-tapered to `order + 1` taps.
fn lowpass_taps(rate: f64, corner: f64) -> Vec<f64> {
    let cutoff = corner / rate;
    let gain = 0.5 / cutoff;
    let mut spectrum = vec![Complex::new(0.0, 0.0); LPF_DESIGN_SIZE / 2 + 1];
    for (i, bin) in spectrum.iter_mut().enumerate() {
        if i as f64 / LPF_DESIGN_SIZE as f64 <= cutoff {
            *bin = Complex::new(gain, 0.0);
        }
    }
    let mut planner = RealFftPlanner::<f64>::new();
    let ifft = planner.plan_fft_inverse(LPF_DESIGN_SIZE);
    let mut impulse = vec![0.0; LPF_DESIGN_SIZE];
    ifft.process(&mut spectrum, &mut impulse)
        .expect("inverse fft of a well-formed spectrum");
    let taps = LPF_ORDER + 1;
    (0..taps)
        .map(|i| {
            let index = (LPF_DESIGN_SIZE - LPF_ORDER / 2 + i) % LPF_DESIGN_SIZE;
            impulse[index] / LPF_DESIGN_SIZE as f64 * hamming(i, taps)
        })
        .collect()
}

/// One spectral kernel: the first FFT bin it reads and a weight per bin.
struct BandKernel {
    first_bin: usize,
    weights: Vec<f64>,
}

fn band_kernels(decimated_rate: f64) -> Vec<BandKernel> {
    let q = Q_STRETCH * (2f64.powf(1.0 / SEMITONES as f64) - 1.0);
    (0..BANDS)
        .map(|b| {
            let centre = band_frequency(b) * FRAME as f64 / decimated_rate;
            let width = centre * q;
            let begin = centre - width / 2.0;
            let end = begin + width;
            let first_bin = begin.ceil() as usize;
            let mut weights: Vec<f64> = (first_bin..=end.floor() as usize)
                .map(|bin| 1.0 - (2.0 * PI * (bin as f64 - begin) / width).cos())
                .collect();
            let sum: f64 = weights.iter().sum();
            for w in &mut weights {
                *w = *w / sum * band_frequency(b);
            }
            BandKernel { first_bin, weights }
        })
        .collect()
}

/// Streaming detector: feed interleaved samples as they decode, then
/// [`finish`](Self::finish).
pub struct KeyFinder {
    factor: usize,
    taps: Vec<f64>,
    history: Vec<f64>,
    history_pos: usize,
    phase: usize,
    pending: Vec<f64>,
    fft: Arc<dyn RealToComplex<f64>>,
    window: Vec<f64>,
    kernels: Vec<BandKernel>,
    chroma_sum: [f64; BANDS],
    hops: usize,
}

impl KeyFinder {
    pub fn new(sample_rate: u32) -> Self {
        let last = band_frequency(BANDS - 1);
        let factor = ((sample_rate as f64 / 2.0 / (last * 1.10)).floor() as usize).max(1);
        let decimated_rate = (sample_rate as usize / factor) as f64;
        let mut planner = RealFftPlanner::<f64>::new();
        Self {
            factor,
            taps: lowpass_taps(sample_rate as f64, last * 1.012),
            history: vec![0.0; LPF_ORDER + 1],
            history_pos: 0,
            phase: 0,
            pending: Vec::with_capacity(FRAME * 2),
            fft: planner.plan_fft_forward(FRAME),
            window: (0..FRAME).map(|n| blackman(n, FRAME)).collect(),
            kernels: band_kernels(decimated_rate),
            chroma_sum: [0.0; BANDS],
            hops: 0,
        }
    }

    /// Interleaved samples, any channel count; channels are averaged.
    pub fn feed(&mut self, interleaved: &[f32], channels: usize) {
        let channels = channels.max(1);
        for frame in interleaved.chunks_exact(channels) {
            let mono = frame.iter().map(|s| *s as f64).sum::<f64>() / channels as f64;
            self.push_mono(mono);
        }
        self.process_ready_frames();
    }

    // FIR history is a ring; the filtered output is only computed on the
    // samples that survive decimation, which is what makes the filter cheap.
    fn push_mono(&mut self, sample: f64) {
        self.history[self.history_pos] = sample;
        self.history_pos = (self.history_pos + 1) % self.history.len();
        if self.phase == 0 {
            let len = self.history.len();
            let mut acc = 0.0;
            // taps[0] multiplies the newest sample, like a causal FIR; the
            // group delay is the same for every band so it does not matter.
            let mut idx = (self.history_pos + len - 1) % len;
            for tap in &self.taps {
                acc += tap * self.history[idx];
                idx = (idx + len - 1) % len;
            }
            self.pending.push(acc);
        }
        self.phase = (self.phase + 1) % self.factor;
    }

    fn process_ready_frames(&mut self) {
        let mut start = 0;
        while start + FRAME <= self.pending.len() {
            self.analyse_frame(start);
            start += HOP;
        }
        if start > 0 {
            self.pending.drain(..start);
        }
    }

    fn analyse_frame(&mut self, start: usize) {
        let mut input: Vec<f64> = self.pending[start..start + FRAME]
            .iter()
            .zip(&self.window)
            .map(|(s, w)| s * w)
            .collect();
        let mut spectrum = self.fft.make_output_vec();
        if self.fft.process(&mut input, &mut spectrum).is_err() {
            return;
        }
        for (b, kernel) in self.kernels.iter().enumerate() {
            let mut sum = 0.0;
            for (j, w) in kernel.weights.iter().enumerate() {
                if let Some(bin) = spectrum.get(kernel.first_bin + j) {
                    sum += bin.norm() * w;
                }
            }
            self.chroma_sum[b] += sum;
        }
        self.hops += 1;
    }

    /// The key, with the winning cosine similarity as a 0..1 confidence; `None`
    /// when the audio was silence or too short to frame.
    pub fn finish(mut self) -> Option<(Key, f32)> {
        // Zero-pad the tail so every hop that started gets a full frame, the
        // way the reference treats the end of a track.
        if !self.pending.is_empty() {
            let padded_hops = self.pending.len().div_ceil(HOP);
            let target = FRAME + (padded_hops - 1) * HOP;
            self.pending.resize(target.max(self.pending.len()), 0.0);
            self.process_ready_frames();
        }
        if self.hops == 0 {
            return None;
        }
        let chroma: Vec<f64> = self
            .chroma_sum
            .iter()
            .map(|s| s / self.hops as f64)
            .collect();
        classify(&chroma)
    }
}

fn profile(weights: &[f64; SEMITONES]) -> [f64; BANDS] {
    let mut out = [0.0; BANDS];
    for o in 0..OCTAVES {
        for s in 0..SEMITONES {
            out[o * SEMITONES + s] = OCTAVE_WEIGHTS[o] * weights[s];
        }
    }
    out
}

/// Cosine similarity between the chroma and a profile whose tonic sits on
/// pitch class `root` (0 = C) in every octave.
fn similarity(chroma: &[f64], profile: &[f64; BANDS], root: usize) -> f64 {
    let mut dot = 0.0;
    let mut norm_profile = 0.0;
    let mut norm_chroma = 0.0;
    for o in 0..OCTAVES {
        for s in 0..SEMITONES {
            let p = profile[o * SEMITONES + (s + SEMITONES - root) % SEMITONES];
            let c = chroma[o * SEMITONES + s];
            dot += c * p;
            norm_profile += p * p;
            norm_chroma += c * c;
        }
    }
    if norm_profile > 0.0 && norm_chroma > 0.0 {
        dot / (norm_profile.sqrt() * norm_chroma.sqrt())
    } else {
        0.0
    }
}

/// The best-matching key over a 72-band chroma vector, or `None` for silence.
pub fn classify(chroma: &[f64]) -> Option<(Key, f32)> {
    if chroma.len() != BANDS {
        return None;
    }
    let major = profile(&MAJOR);
    let minor = profile(&MINOR);
    let mut best: Option<(Key, f64)> = None;
    // Same order as the reference: tonic A upwards, major before minor, so
    // ties resolve identically.
    for step in 0..SEMITONES {
        let root = (9 + step) % SEMITONES;
        for (is_major, prof) in [(true, &major), (false, &minor)] {
            let score = similarity(chroma, prof, root);
            if score > best.map_or(0.0, |(_, s)| s) {
                best = Some((
                    Key {
                        root: root as u8,
                        is_major,
                    },
                    score,
                ));
            }
        }
    }
    best.map(|(key, score)| (key, score.clamp(0.0, 1.0) as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, seconds: f32, freqs: &[f64]) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / rate as f64;
                freqs
                    .iter()
                    .map(|f| (2.0 * PI * f * t).sin() as f32 * 0.2)
                    .sum()
            })
            .collect()
    }

    fn detect(rate: u32, samples: &[f32]) -> Option<Key> {
        let mut kf = KeyFinder::new(rate);
        for chunk in samples.chunks(4096) {
            kf.feed(chunk, 1);
        }
        kf.finish().map(|(k, _)| k)
    }

    #[test]
    fn the_decimation_factor_lands_near_four_kilohertz() {
        assert_eq!(KeyFinder::new(44_100).factor, 10);
        assert_eq!(KeyFinder::new(48_000).factor, 11);
        assert_eq!(KeyFinder::new(22_050).factor, 5);
    }

    #[test]
    fn band_zero_is_c1_and_band_45_is_a4() {
        assert!((band_frequency(0) - 32.7032).abs() < 0.001);
        assert!((band_frequency(45) - 440.0).abs() < 1e-9);
        assert!((band_frequency(BANDS - 1) - 1975.533).abs() < 0.001);
    }

    #[test]
    fn a_c_major_scale_is_c_major() {
        // C4 D4 E4 F4 G4 A4 B4 C5 held together, with the tonic doubled.
        let freqs = [
            261.63, 293.66, 329.63, 349.23, 392.0, 440.0, 493.88, 523.25, 130.81,
        ];
        let key = detect(44_100, &tone(44_100, 12.0, &freqs)).expect("a key");
        assert_eq!(key.name(), "C");
    }

    #[test]
    fn an_a_minor_triad_with_its_scale_is_a_minor() {
        let freqs = [220.0, 261.63, 329.63, 110.0, 440.0, 293.66, 349.23, 392.0];
        let key = detect(48_000, &tone(48_000, 12.0, &freqs)).expect("a key");
        assert_eq!(key.name(), "Am");
    }

    #[test]
    fn silence_is_not_a_key() {
        assert!(detect(44_100, &vec![0.0; 44_100 * 10]).is_none());
        assert!(detect(44_100, &[]).is_none());
    }

    #[test]
    fn stereo_is_averaged_not_doubled() {
        let mono = tone(44_100, 10.0, &[261.63, 329.63, 392.0]);
        let stereo: Vec<f32> = mono.iter().flat_map(|s| [*s, *s]).collect();
        let mut kf = KeyFinder::new(44_100);
        kf.feed(&stereo, 2);
        assert_eq!(kf.finish().map(|(k, _)| k.name()), Some("C".into()));
    }
}
