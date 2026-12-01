//! The models: Silero's speech detector, Parakeet (speech-to-text), TitaNet (voiceprints) and pyannote's
//! segmentation (where the voice changes), through sherpa-onnx.
use std::sync::{Mutex, OnceLock};

use sherpa_onnx::{
    FastClusteringConfig, OfflineModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig, OfflineSpeakerSegmentationModelConfig,
    OfflineSpeakerSegmentationPyannoteModelConfig, OfflineTransducerModelConfig, SileroVadModelConfig,
    SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig, VadModelConfig, VoiceActivityDetector,
};

pub const RATE: usize = 16000;
pub const WINDOW: usize = 512; // samples the speech detector hears at a time
pub const PAUSE: f32 = 0.4; // seconds of silence that end a stretch of speech, unless told otherwise
/// Once it hears speech, the detector takes the stretch to have begun this long before (sherpa-onnx's
/// voice-activity-detector.cc: two windows and the least a stretch can last).
pub const LEAD: usize = 2 * WINDOW + RATE / 4;

pub struct Models {
    folder: String,
    recogniser: OfflineRecognizer,
    extractor: OnceLock<Mutex<SpeakerEmbeddingExtractor>>,
    segmenter: OnceLock<Mutex<OfflineSpeakerDiarization>>,
}

/// What a piece of sound says, and when each word starts (seconds into it); the words joined are the text.
pub struct Heard {
    pub text: String,
    pub words: Vec<(f32, String)>,
}

impl Models {
    /// Loads the speech model (about a second); the voice models load when first used.
    pub fn load(folder: &str) -> Result<Self, String> {
        let path = |name: &str| Some(format!("{folder}/{name}"));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(4) as i32;
        let recogniser = OfflineRecognizer::create(&OfflineRecognizerConfig {
            model_config: OfflineModelConfig {
                transducer: OfflineTransducerModelConfig {
                    encoder: path("parakeet/encoder.onnx"),
                    decoder: path("parakeet/decoder.onnx"),
                    joiner: path("parakeet/joiner.onnx"),
                },
                tokens: path("parakeet/tokens.txt"),
                model_type: Some("nemo_transducer".into()),
                num_threads: threads, // (more only spin: 8 cost twice the CPU of 4 for the same speed)
                ..Default::default()
            },
            ..Default::default()
        })
        .ok_or_else(|| format!("the speech model in {folder}/parakeet couldn't be loaded"))?;
        Ok(Self { folder: folder.into(), recogniser, extractor: OnceLock::new(), segmenter: OnceLock::new() })
    }

    /// A speech detector that ends a stretch at a pause of this many seconds, and holds up to `holds` seconds.
    pub fn detector(&self, pause: f32, holds: f32) -> VoiceActivityDetector {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(format!("{}/silero_vad.onnx", self.folder)),
                min_silence_duration: pause,
                threshold: 0.5, // (these four as sherpa-onnx's Python has them by default: here they'd be 0)
                min_speech_duration: 0.25,
                window_size: WINDOW as i32,
                max_speech_duration: 20.0,
            },
            sample_rate: RATE as i32,
            num_threads: 1,
            ..Default::default()
        };
        VoiceActivityDetector::create(&config, holds).expect("the speech detector (silero_vad.onnx)")
    }

    pub fn recognise(&self, samples: &[f32]) -> Heard {
        let stream = self.recogniser.create_stream();
        stream.accept_waveform(RATE as i32, samples);
        self.recogniser.decode(&stream);
        let Some(result) = stream.get_result() else {
            return Heard { text: String::new(), words: Vec::new() };
        };
        let mut words: Vec<(f32, String)> = Vec::new();
        for (piece, at) in result.tokens.iter().zip(result.timestamps.unwrap_or_default()) {
            match words.last_mut() {
                Some(word) if !piece.starts_with(' ') => word.1.push_str(piece),
                _ => words.push((at, piece.clone())),
            }
        }
        Heard { text: result.text, words }
    }

    /// The stretches of speech in samples: where each starts (in samples), and its sound.
    pub fn stretches(&self, samples: &[f32], pause: f32) -> Vec<(usize, Vec<f32>)> {
        let detector = self.detector(pause, (samples.len() / RATE + 10).max(60) as f32);
        for window in samples.chunks(WINDOW) {
            detector.accept_waveform(window);
        }
        detector.flush();
        let mut found = Vec::new();
        while let Some(stretch) = detector.front() {
            found.push((stretch.start() as usize, stretch.samples().to_vec()));
            detector.pop();
        }
        found
    }

    fn voice_model(&self) -> SpeakerEmbeddingExtractorConfig {
        SpeakerEmbeddingExtractorConfig {
            model: Some(format!("{}/titanet_small.onnx", self.folder)),
            num_threads: 2,
            ..Default::default()
        }
    }

    /// A unit vector; voiceprints of the same voice point the same way. Too short to tell (a few ms): all zeros.
    pub fn voiceprint(&self, samples: &[f32]) -> Vec<f32> {
        let extractor = self
            .extractor
            .get_or_init(|| {
                Mutex::new(SpeakerEmbeddingExtractor::create(&self.voice_model()).expect("the voice model"))
            })
            .lock()
            .unwrap();
        let nobody = vec![0.0; extractor.dim() as usize];
        let Some(stream) = extractor.create_stream() else { return nobody };
        stream.accept_waveform(RATE as i32, samples);
        stream.input_finished();
        if !extractor.is_ready(&stream) {
            return nobody;
        }
        let Some(print) = extractor.compute(&stream) else { return nobody };
        let length = print.iter().map(|x| x * x).sum::<f32>().sqrt();
        if print.is_empty() || length == 0.0 { nobody } else { print.iter().map(|x| x / length).collect() }
    }

    /// Where the voice changes in samples (seconds), by pyannote's segmentation model: every change it hears.
    pub fn changes(&self, samples: &[f32]) -> Vec<f32> {
        let segmenter = self
            .segmenter
            .get_or_init(|| {
                Mutex::new(
                    OfflineSpeakerDiarization::create(&OfflineSpeakerDiarizationConfig {
                        segmentation: OfflineSpeakerSegmentationModelConfig {
                            pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                                model: Some(format!("{}/segmentation.onnx", self.folder)),
                                ..Default::default()
                            },
                            num_threads: 2,
                            ..Default::default()
                        },
                        embedding: self.voice_model(),
                        clustering: FastClusteringConfig { num_clusters: -1, threshold: 0.3, ..Default::default() },
                        min_duration_on: 0.2,
                        min_duration_off: 0.3,
                    })
                    .expect("the segmentation model"),
                )
            })
            .lock()
            .unwrap();
        let Some(found) = segmenter.process(samples) else { return Vec::new() };
        let found = found.sort_by_start_time();
        let mut changes: Vec<f32> = found
            .windows(2)
            .filter(|pair| pair[0].speaker != pair[1].speaker)
            .map(|pair| if pair[1].start < pair[0].end { pair[1].start } else { (pair[0].end + pair[1].start) / 2.0 })
            .collect();
        changes.sort_by(f32::total_cmp);
        changes.dedup();
        changes
    }
}
