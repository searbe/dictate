//! Recordings as files: read into 16 kHz mono samples (Ogg Opus as Dictate writes it, or 16-bit WAV, whichever
//! the file holds: told by how it starts, not by its name), and written as 16-bit WAV or Ogg Opus.
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use ogg::reading::PacketReader;
use ogg::writing::{PacketWriteEndInfo, PacketWriter};

use crate::models::RATE;

const FRAME: usize = RATE / 50; // samples in an Opus packet: 20 ms
const LONGEST: usize = RATE * 120 / 1000; // samples in the longest packet Opus allows: 120 ms

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// The recording at path, as 16 kHz mono samples (full scale 1).
pub fn read(path: &Path) -> io::Result<Vec<f32>> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|_| bad("not a recording: too short"))?;
    file.seek(SeekFrom::Start(0))?;
    match &magic {
        b"OggS" => read_opus(file),
        b"RIFF" => read_wav(file),
        _ => Err(bad("not a recording: neither Ogg nor WAV")),
    }
}

/// An Ogg Opus file's sound. As a player does (RFC 7845), the samples the encoder led with (the pre-skip its
/// first packet gives) are dropped, and it ends where the last page says it does, so it's as long as what was
/// recorded. A file cut short (a crash, a full disk) gives what's whole of it.
fn read_opus(file: File) -> io::Result<Vec<f32>> {
    let mut packets = PacketReader::new(io::BufReader::new(file));
    let head = packets.read_packet().map_err(|err| bad(err.to_string()))?.ok_or_else(|| bad("an empty Ogg file"))?.data;
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Err(bad("an Ogg file, but not Opus"));
    }
    if head[18] != 0 {
        return Err(bad("Opus with more than two channels"));
    }
    let lead = u16::from_le_bytes([head[10], head[11]]) as u64; // (at 48 kHz, as everything Ogg Opus counts)
    // (a stereo file is mixed to mono by the decoder)
    let mut decoder = opus::Decoder::new(RATE as u32, opus::Channels::Mono).map_err(|err| bad(err.to_string()))?;
    let (mut samples, mut ends, mut buffer) = (Vec::new(), 0u64, vec![0f32; LONGEST]);
    let mut first = true;
    while let Ok(Some(packet)) = packets.read_packet() {
        if std::mem::take(&mut first) && packet.data.starts_with(b"OpusTags") {
            continue;
        }
        match decoder.decode_float(&packet.data, &mut buffer, false) {
            Ok(n) => samples.extend_from_slice(&buffer[..n]),
            Err(err) => {
                crate::log!("audio: a packet that isn't Opus, left out: {err}");
                continue;
            }
        }
        ends = packet.absgp_page();
    }
    let per = 48000 / RATE as u64;
    let skip = ((lead / per) as usize).min(samples.len());
    samples.drain(..skip);
    samples.truncate((ends.saturating_sub(lead) / per) as usize);
    Ok(samples)
}

/// Where a WAV file's samples are, and what they are.
struct Wav {
    rate: u32,
    channels: usize,
    at: u64,  // where its samples start in the file,
    len: u64, // and how many bytes of them there are
}

/// Read a WAV file's chunks up to its samples. 16-bit only: what Dictate and pw-record write.
fn wav_head(file: &mut File) -> io::Result<Wav> {
    let size = file.metadata()?.len();
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff).map_err(|_| bad("not a WAV file"))?;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" {
        return Err(bad("not a WAV file"));
    }
    let (mut format, mut at) = (None, 12u64);
    loop {
        let mut chunk = [0u8; 8];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut chunk).map_err(|_| bad("a WAV file with no samples"))?;
        let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        at += 8;
        if &chunk[..4] == b"fmt " {
            let mut fmt = [0u8; 16];
            file.read_exact(&mut fmt).map_err(|_| bad("a WAV file cut short"))?;
            let kind = u16::from_le_bytes([fmt[0], fmt[1]]);
            let channels = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
            let rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
            if !(kind == 1 || kind == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                return Err(bad("a WAV file that isn't 16-bit"));
            }
            format = Some((rate, channels));
        } else if &chunk[..4] == b"data" {
            let (rate, channels) = format.ok_or_else(|| bad("a WAV file that doesn't say what it holds"))?;
            // (a program that wrote it as it went, like pw-record, may not have known how long it would be)
            let rest = size.saturating_sub(at);
            let len = if len == 0 || len > rest { rest } else { len };
            return Ok(Wav { rate, channels, at, len: len - len % (2 * channels as u64) });
        }
        at += len + len % 2;
    }
}

fn read_wav(mut file: File) -> io::Result<Vec<f32>> {
    let wav = wav_head(&mut file)?;
    let mut bytes = vec![0u8; wav.len as usize];
    file.seek(SeekFrom::Start(wav.at))?;
    file.read_exact(&mut bytes)?;
    let sample = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0;
    let mono: Vec<f32> = bytes
        .chunks_exact(2 * wav.channels)
        .map(|frame| frame.chunks_exact(2).map(sample).sum::<f32>() / wav.channels as f32)
        .collect();
    if wav.rate as usize == RATE || mono.is_empty() {
        return Ok(mono);
    }
    // Recorded at another rate (not by Dictate): each sample taken from between the two nearest. Rough (no
    // filter), but as long as it was, which is what a transcript's times need.
    let n = (mono.len() as f64 * RATE as f64 / wav.rate as f64).round() as usize;
    let step = wav.rate as f64 / RATE as f64;
    let last = mono.len() - 1;
    Ok((0..n)
        .map(|i| {
            let at = i as f64 * step;
            let (k, part) = (at as usize, at.fract() as f32);
            let (a, b) = (mono[k.min(last)], mono[(k + 1).min(last)]);
            a + (b - a) * part
        })
        .collect())
}

fn to_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect()
}

fn wav_header(bytes: u64, rate: u32) -> Vec<u8> {
    let len = bytes.min(u32::MAX as u64 - 36) as u32;
    let mut head = b"RIFF".to_vec();
    head.extend((36 + len).to_le_bytes());
    head.extend(b"WAVEfmt ");
    head.extend(16u32.to_le_bytes());
    head.extend(1u16.to_le_bytes()); // PCM,
    head.extend(1u16.to_le_bytes()); // mono,
    head.extend(rate.to_le_bytes());
    head.extend((rate * 2).to_le_bytes()); // (bytes a second)
    head.extend(2u16.to_le_bytes()); // (bytes a sample)
    head.extend(16u16.to_le_bytes()); // 16 bits
    head.extend(b"data");
    head.extend(len.to_le_bytes());
    head
}

/// Write mono samples (full scale 1: louder is clipped) as a 16-bit WAV at rate.
pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> io::Result<()> {
    let bytes = to_bytes(samples);
    let mut file = BufWriter::new(File::create(path)?);
    file.write_all(&wav_header(bytes.len() as u64, rate))?;
    file.write_all(&bytes)?;
    file.flush()
}

/// Write the 16-bit WAV at `from`, from start to end seconds into it (end None: to its end), as the WAV `out`
/// (mono). Only that part is read: a call's WAV is about 115 MB an hour.
pub fn wav_part(from: &Path, start: f64, end: Option<f64>, out: &Path) -> io::Result<()> {
    let mut file = File::open(from)?;
    let wav = wav_head(&mut file)?;
    let frame = 2 * wav.channels as u64;
    let frames = wav.len / frame;
    let first = ((start.max(0.0) * wav.rate as f64) as u64).min(frames);
    let count = match end {
        Some(end) => (((end - start).max(0.0) * wav.rate as f64) as u64).min(frames - first),
        None => frames - first,
    };
    let mut bytes = vec![0u8; (count * frame) as usize];
    file.seek(SeekFrom::Start(wav.at + first * frame))?;
    file.read_exact(&mut bytes)?;
    if wav.channels > 1 {
        let mixed = |f: &[u8]| {
            let sum: i32 = f.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as i32).sum();
            ((sum / wav.channels as i32) as i16).to_le_bytes()
        };
        bytes = bytes.chunks_exact(frame as usize).flat_map(mixed).collect();
    }
    let mut file = BufWriter::new(File::create(out)?);
    file.write_all(&wav_header(bytes.len() as u64, wav.rate))?;
    file.write_all(&bytes)?;
    file.flush()
}

/// Write 16 kHz mono samples (full scale 1) as an Ogg Opus file, as a recording is written.
pub fn write_opus(path: &Path, samples: &[f32]) -> io::Result<()> {
    let mut opus = Opus::new(File::create(path)?)?;
    for second in samples.chunks(RATE) {
        opus.write(&to_bytes(second))?;
    }
    opus.finish()
}

/// An Ogg Opus file being written (RFC 7845): 16 kHz mono in 20 ms packets, a page a second.
pub struct Opus {
    encoder: opus::Encoder,
    pages: PacketWriter<'static, BufWriter<File>>,
    waiting: Vec<i16>,        // less than a packet's worth: encoded with what comes next
    held: Option<Vec<u8>>,    // the last packet encoded: written once it's known whether it's the last of all
    packets: u64,
    samples: u64,             // heard so far
    lead: u64,                // samples (at 48 kHz, as Ogg Opus counts) a player skips at the start
}

const SERIAL: u32 = 0x44696374; // "Dict": the stream's number within the file (there's only the one)

impl Opus {
    pub fn new(file: File) -> io::Result<Self> {
        let oops = |err: opus::Error| io::Error::other(err.to_string());
        let mut encoder = opus::Encoder::new(RATE as u32, opus::Channels::Mono, opus::Application::Audio).map_err(oops)?;
        let lead = encoder.get_lookahead().map_err(oops)? as u64 * (48000 / RATE as u64);
        let mut pages = PacketWriter::new(BufWriter::new(file));
        let mut head = b"OpusHead\x01\x01".to_vec(); // version 1, one channel
        head.extend((lead as u16).to_le_bytes());
        head.extend((RATE as u32).to_le_bytes()); // (what it was recorded at: for information)
        head.extend([0, 0, 0]); // no gain; mono or stereo, in the usual order
        pages.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        let mut tags = b"OpusTags".to_vec();
        tags.extend(7u32.to_le_bytes());
        tags.extend(b"Dictate");
        tags.extend(0u32.to_le_bytes());
        pages.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self { encoder, pages, waiting: Vec::new(), held: None, packets: 0, samples: 0, lead })
    }

    /// More of the sound: 16-bit samples, as bytes.
    pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.waiting.extend(chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        self.samples += chunk.len() as u64 / 2;
        let whole = self.waiting.len() / FRAME * FRAME;
        let frames: Vec<i16> = self.waiting.drain(..whole).collect();
        for frame in frames.chunks(FRAME) {
            self.packet(frame, false)?;
        }
        Ok(())
    }

    fn packet(&mut self, frame: &[i16], last: bool) -> io::Result<()> {
        let encoded = self.encoder.encode_vec(frame, 4000).map_err(|err| io::Error::other(err.to_string()))?;
        if let Some(before) = self.held.replace(encoded) {
            self.put(before, false)?;
        }
        if last {
            let held = self.held.take().unwrap();
            self.put(held, true)?;
        }
        Ok(())
    }

    fn put(&mut self, packet: Vec<u8>, last: bool) -> io::Result<()> {
        self.packets += 1;
        let (end, position) = if last {
            // (where the sound really ends: a player drops the rest of the last packet)
            (PacketWriteEndInfo::EndStream, self.lead + self.samples * (48000 / RATE as u64))
        } else if self.packets % 50 == 0 {
            (PacketWriteEndInfo::EndPage, self.packets * 960)
        } else {
            (PacketWriteEndInfo::NormalPacket, self.packets * 960)
        };
        self.pages.write_packet(packet, SERIAL, end, position)?;
        if self.packets % 50 == 0 {
            self.pages.inner_mut().flush()?; // (on disk a second at a time: what's recorded outlasts a crash)
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        // The encoder is `lead` behind: a packet or two of silence more brings out the end of what was heard.
        let mut rest = std::mem::take(&mut self.waiting);
        let through = (rest.len() + (self.lead as usize).div_ceil(48000 / RATE)).div_ceil(FRAME).max(1) * FRAME;
        rest.resize(through, 0);
        let frames = rest.len() / FRAME;
        for (k, frame) in rest.chunks(FRAME).enumerate() {
            self.packet(frame, k == frames - 1)?;
        }
        self.pages.inner_mut().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-audio-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn tone(hz: f32, samples: usize) -> Vec<f32> {
        (0..samples).map(|i| 0.2 * (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin()).collect()
    }

    /// How far apart two sounds are, against how loud the first is (0: the same; 1: nothing alike).
    fn apart(a: &[f32], b: &[f32]) -> f32 {
        let error: f32 = a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum();
        let power: f32 = a.iter().map(|x| x.powi(2)).sum();
        (error / power).sqrt()
    }

    #[test]
    fn an_ogg_opus_file_reads_back_as_long_as_what_was_written_and_sounding_the_same() {
        let folder = folder("opus");
        for samples in [RATE * 3, RATE * 2 + 137, FRAME, 5] {
            let sound = tone(220.0, samples);
            write_opus(&folder.join("tone.ogg"), &sound).unwrap();
            let back = read(&folder.join("tone.ogg")).unwrap();
            assert_eq!(back.len(), sound.len());
            if samples > RATE {
                // (after the first tenth of a second, while the encoder settles)
                let far = apart(&sound[RATE / 10..], &back[RATE / 10..]);
                assert!(far < 0.2, "{far}");
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_recording_written_a_piece_at_a_time_reads_back_whole() {
        let folder = folder("pieces");
        let sound = tone(330.0, RATE * 2);
        let mut opus = Opus::new(File::create(folder.join("call.ogg")).unwrap()).unwrap();
        for piece in sound.chunks(RATE / 10 + 7) {
            opus.write(&to_bytes(piece)).unwrap();
        }
        opus.finish().unwrap();
        let back = read(&folder.join("call.ogg")).unwrap();
        assert_eq!(back.len(), sound.len());
        assert!(apart(&sound[RATE / 10..], &back[RATE / 10..]) < 0.2);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_ogg_opus_file_cut_short_gives_what_is_whole_of_it() {
        let folder = folder("short");
        let file = folder.join("call.ogg");
        write_opus(&file, &tone(220.0, RATE * 4)).unwrap();
        let whole = std::fs::read(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() * 3 / 4]).unwrap();
        let back = read(&file).unwrap();
        assert!(back.len() > RATE * 2 && back.len() < RATE * 4, "{}", back.len());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_wav_reads_back_as_it_was_written() {
        let folder = folder("wav");
        let sound = tone(220.0, RATE + 3);
        write_wav(&folder.join("tone.wav"), &sound, RATE as u32).unwrap();
        let back = read(&folder.join("tone.wav")).unwrap();
        assert_eq!(back.len(), sound.len());
        assert!(sound.iter().zip(&back).all(|(a, b)| (a - b).abs() < 1.0 / 16000.0));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn sound_louder_than_full_scale_is_clipped_in_a_wav_not_wrapped_round() {
        let folder = folder("clip");
        write_wav(&folder.join("loud.wav"), &[1.5, -1.5, 0.0], RATE as u32).unwrap();
        let back = read(&folder.join("loud.wav")).unwrap();
        assert!(back[0] > 0.99 && back[1] < -0.99 && back[2] == 0.0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_stereo_wav_at_another_rate_reads_as_mono_at_ours_and_as_long() {
        let folder = folder("stereo");
        let mut bytes = wav_header(48000 * 2 * 2, 48000);
        bytes[22] = 2; // two channels
        for i in 0..48000 {
            let left = ((0.4 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48000.0).sin()) * 32767.0) as i16;
            bytes.extend(left.to_le_bytes());
            bytes.extend(0i16.to_le_bytes()); // (nothing on the right: mixed, half as loud)
        }
        std::fs::write(folder.join("stereo.wav"), bytes).unwrap();
        let back = read(&folder.join("stereo.wav")).unwrap();
        assert_eq!(back.len(), RATE);
        let far = apart(&tone(220.0, RATE), &back);
        assert!(far < 0.05, "{far}");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_recording_is_told_by_what_is_in_it_not_by_its_name() {
        let folder = folder("name");
        write_opus(&folder.join("really-opus.wav"), &tone(220.0, RATE)).unwrap();
        assert_eq!(read(&folder.join("really-opus.wav")).unwrap().len(), RATE);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_that_is_not_a_recording_or_is_missing_is_an_error() {
        let folder = folder("broken");
        std::fs::write(folder.join("broken.ogg"), b"audio").unwrap();
        assert!(read(&folder.join("broken.ogg")).is_err());
        std::fs::write(folder.join("empty.ogg"), b"").unwrap();
        assert!(read(&folder.join("empty.ogg")).is_err());
        assert!(read(&folder.join("none.ogg")).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn part_of_a_wav_is_cut_out_by_its_seconds() {
        let folder = folder("part");
        let sound: Vec<f32> = (0..RATE * 3).map(|i| (i / RATE) as f32 / 10.0).collect(); // 0, 0.1, 0.2: a second each
        write_wav(&folder.join("whole.wav"), &sound, RATE as u32).unwrap();
        let part = |start, end| {
            wav_part(&folder.join("whole.wav"), start, end, &folder.join("part.wav")).unwrap();
            read(&folder.join("part.wav")).unwrap()
        };
        let middle = part(1.0, Some(2.0));
        assert_eq!(middle.len(), RATE);
        assert!(middle.iter().all(|s| (s - 0.1).abs() < 0.001));
        let rest = part(2.5, None);
        assert_eq!(rest.len(), RATE / 2);
        assert!(rest.iter().all(|s| (s - 0.2).abs() < 0.001));
        assert_eq!(part(2.0, Some(60.0)).len(), RATE); // (no more than there is)
        assert_eq!(part(60.0, None).len(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
