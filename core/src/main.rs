//! Dictate's speech-to-text and voice models, as one program: started by Dictate, which sends it requests and
//! sound on its input and reads answers and events from its output (proto.rs) until it closes the input.
//! Usage: dictate-core <models folder>
//!
//! Requests (the header's "op"; one with an "id" is answered with a header carrying the same "id"):
//! - `load`: load the speech model now (else it's loaded when first needed).
//! - `recognise`, with samples (f32): `text`, and `words` ([seconds into it, word]).
//! - `stretches`, `pause`, with samples: `stretches` ([start, length], in samples) and, in a block, their sound.
//! - `voiceprint`, with samples: a block of 192 f32 (a unit vector).
//! - `changes`, with samples: `changes` (seconds: where the voice changes).
//! - `llm` (the language model's server, llm.rs), `do`: `warm` (`mode`: "gpu" or "cpu", `hold`), `release`,
//!   `keep` (`on`), `stop` (`if_idle`), `to_gpu`, `mode`, `gpu_ok`, `gpu_present`; and `chat` (`system`, `user`,
//!   `max_tokens`, `temperature`, `schema`, `timeout`, `hold`, `mode`: answered with `text`, or `error`, or `cut`:
//!   the answer wasn't whole), `tokens` (`text`), `fits` (`system`, `user`, `max_tokens`). Each with `setup`:
//!   where the server and models are (`server`, `gpu_model`, `cpu_model`), `context` and `idle`.
//! - `ear`, `ear` (a number of Dictate's choosing), `whole`, `path`, `pause`, `text`, `preview`, `piece`: start
//!   transcribing a recording as it's made (live.rs). Then `push` with 16-bit samples, `anew`, and `finish`
//!   (answered with the whole `text`), each with its `ear`.
//! - `record`, `rec` (a number of Dictate's choosing), `program` (pw-record and its arguments), `path` (the Ogg
//!   Opus file to save), `ear` (the ear to pass it to, if any), `chunks` (whether Dictate wants the sound too):
//!   start recording (record.rs); answered once it has, or with `error`. Then `hush`, `on`, and `stop`
//!   (answered once everything recorded is saved and passed on), each with its `rec`.
//! - `call`, `call` (a number of Dictate's choosing), `voices`, `segmenter` (which of those models are there):
//!   `remembered` ([name, voiceprint]: voices to recognise): a call being transcribed (call.rs), which sends
//!   `transcript` events. An `ear` started with its `call` and `who` ("me" or "them") sends what it hears
//!   there, not to Dictate; a `record` with its `call` passes it what the speakers play. Then, each with its
//!   `call`: `mute` (`who`, `on`), `rename` (`label`, `name`: answered with the voice's `sound`),
//!   `voiceprints` (answered with `voices`: [label, sound]), `say` and `previewing` (a stretch, or what's being
//!   said, given whole: Dictate's tests), `played` with 16-bit samples (the speakers', when nothing records
//!   them), and `end_call`, once its ears have finished (answered once everything heard is in the transcript).
use dictate_core::{call, echo, live, llm, log, models, proto, record, voices};

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::os::fd::FromRawFd;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};
use std::thread;

use serde_json::{Value, json};

use models::Models;
use proto::{Message, floats};

fn main() {
    let folder = std::env::args().nth(1).expect("usage: dictate-core <models folder>");
    // Answers go to what was our output; anything the models print goes to the log, not in among them.
    let answers = unsafe {
        let ours = libc::dup(1);
        libc::dup2(2, 1);
        File::from_raw_fd(ours)
    };
    let (out, outbox) = channel::<Message>();
    thread::spawn(move || {
        let mut answers = BufWriter::new(answers);
        for message in outbox {
            if proto::write(&mut answers, &message).is_err() {
                std::process::exit(0); // Dictate's gone
            }
        }
    });
    let loaded: Arc<OnceLock<Arc<Models>>> = Arc::new(OnceLock::new());
    let models = move || {
        loaded
            .get_or_init(|| match Models::load(&folder) {
                Ok(models) => Arc::new(models),
                Err(why) => {
                    log!("dictate-core: {why}");
                    std::process::exit(1);
                }
            })
            .clone()
    };
    let mut ears: HashMap<u64, live::Ear> = HashMap::new();
    let mut recordings: HashMap<u64, Arc<record::Recording>> = HashMap::new();
    let mut calls: HashMap<u64, Arc<call::Call>> = HashMap::new();
    let llm = llm::Server::new();
    // What's asked of the language model's server, in the order it's asked, without holding anything else up
    // (stopping it can take seconds).
    let (to_llm, for_llm) = channel::<Box<dyn FnOnce() + Send>>();
    thread::spawn(move || for_llm.into_iter().for_each(|ask| ask()));
    let mut requests = BufReader::new(std::io::stdin().lock());
    while let Ok(Some(Message { head, block })) = proto::read(&mut requests) {
        let (id, to, models) = (head["id"].clone(), out.clone(), models.clone());
        let answer = move |head: Value, block: Vec<u8>| {
            let mut head = head;
            head["id"] = id;
            let _ = to.send(Message { head, block });
        };
        let ear = head["ear"].as_u64().unwrap_or(0);
        let rec = head["rec"].as_u64().unwrap_or(0);
        let call = head["call"].as_u64().unwrap_or(0);
        match head["op"].as_str().unwrap_or("") {
            "load" => drop(thread::spawn(move || {
                models();
                answer(json!({}), Vec::new());
            })),
            "recognise" => drop(thread::spawn(move || {
                let heard = models().recognise(&floats(&block));
                answer(json!({"text": heard.text, "words": heard.words}), Vec::new());
            })),
            "stretches" => drop(thread::spawn(move || {
                let pause = head["pause"].as_f64().unwrap_or(models::PAUSE as f64) as f32;
                let found = models().stretches(&floats(&block), pause);
                let places: Vec<(usize, usize)> = found.iter().map(|(at, sound)| (*at, sound.len())).collect();
                let sound: Vec<f32> = found.into_iter().flat_map(|(_, sound)| sound).collect();
                answer(json!({"stretches": places}), proto::bytes(&sound));
            })),
            "voiceprint" => drop(thread::spawn(move || {
                answer(json!({}), proto::bytes(&models().voiceprint(&floats(&block))));
            })),
            "changes" => drop(thread::spawn(move || {
                answer(json!({"changes": models().changes(&floats(&block))}), Vec::new());
            })),
            "ear" => {
                let to = out.clone();
                let sink: Box<dyn Fn(live::Heard) + Send> = match calls.get(&call).cloned() {
                    Some(call) => {
                        let who = head["who"].as_str().unwrap_or("them").to_string();
                        Box::new(move |heard| call.hear(&who, heard))
                    }
                    None => Box::new(move |heard| {
                        let _ = to.send(match heard {
                            live::Heard::Text { start, end, text, words, samples } => Message {
                                head: json!({"event": "text", "ear": ear, "start": start, "end": end, "text": text, "words": words}),
                                block: proto::bytes(&samples),
                            },
                            live::Heard::Preview { start, text, at, tail } => Message {
                                head: json!({"event": "preview", "ear": ear, "start": start, "text": text, "at": at}),
                                block: proto::bytes(&tail),
                            },
                        });
                    }),
                };
                let settings = live::Settings {
                    id: ear,
                    sink,
                    whole: head["whole"].as_bool().unwrap_or(false),
                    path: head["path"].as_str().map(String::from),
                    pause: head["pause"].as_f64().map(|p| p as f32),
                    text: head["text"].as_bool().unwrap_or(false),
                    preview: head["preview"].as_f64().map(|p| p as f32),
                    piece: (head["piece"].as_f64().unwrap_or(live::PIECE as f64) * models::RATE as f64) as usize,
                };
                ears.insert(ear, live::Ear::start(models, settings));
            }
            "push" => drop(ears.get(&ear).map(|ear| ear.push(block))),
            "anew" => drop(ears.get(&ear).map(live::Ear::anew)),
            "finish" => match ears.remove(&ear) {
                Some(ear) => drop(thread::spawn(move || answer(json!({"text": ear.finish()}), Vec::new()))),
                None => answer(json!({"text": ""}), Vec::new()),
            },
            // (for checking voices.rs against what it was ported from: tests/test_voice_grouping.py)
            "group" => drop(thread::spawn(move || {
                let prints: Vec<Vec<f64>> = floats(&block).chunks(192).map(|p| p.iter().map(|x| *x as f64).collect()).collect();
                let remembered = head["known"].as_array().into_iter().flatten().map(|known| {
                    let print = known[1].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
                    (known[0].as_str().unwrap_or("").to_string(), print)
                });
                let mut found = voices::Voices::new(remembered.collect());
                let (mut ids, mut ofs) = (Vec::new(), Vec::new());
                for (part, print) in head["parts"].as_array().into_iter().flatten().zip(prints) {
                    let likely = part[2].as_u64().map(|v| v as usize);
                    ids.push(found.voice(print, part[0].as_f64().unwrap_or(0.0), part[1].as_bool().unwrap_or(false), likely));
                    ofs.push(found.of.clone());
                }
                let labels: Vec<String> = ids.iter().map(|part| found.label(*part)).collect();
                answer(json!({"of": ofs, "labels": labels}), Vec::new());
            })),
            "call" => {
                let flag = |name: &str| head[name].as_bool().unwrap_or(false);
                let remembered = head["remembered"].as_array().into_iter().flatten().map(|voice| {
                    let print = voice[1].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
                    (voice[0].as_str().unwrap_or("").to_string(), print)
                });
                let loaded = Arc::new(models.clone());
                let to = out.clone();
                let tell = move |transcript: call::Transcript| {
                    let lines: Vec<Value> = transcript.lines.iter().map(|l| json!([l.who, l.start, l.end, l.text, l.name, l.pending])).collect();
                    let previews: Vec<Value> = transcript.previews.iter().map(|p| json!([p.start, p.name, p.text])).collect();
                    let head = json!({"event": "transcript", "call": call, "lines": lines, "previews": previews, "added": transcript.added});
                    let _ = to.send(Message { head, block: Vec::new() });
                };
                let new = call::Call::new(loaded, flag("voices"), flag("segmenter"), remembered.collect(), tell);
                calls.insert(call, new);
                answer(json!({}), Vec::new());
            }
            "say" | "previewing" | "mute" | "rename" | "voiceprints" => {
                let Some(call) = calls.get(&call).cloned() else {
                    answer(json!({}), Vec::new());
                    continue;
                };
                let text = |name: &str| head[name].as_str().unwrap_or("").to_string();
                let (who, start) = (text("who"), head["start"].as_f64().unwrap_or(0.0));
                match head["op"].as_str().unwrap_or("") {
                    "say" => {
                        let print: Vec<f64> = floats(&block).iter().map(|x| *x as f64).collect();
                        call.say(&who, start, head["end"].as_f64().unwrap_or(start), &text("text"), (!print.is_empty()).then_some(print));
                    }
                    "previewing" => call.previewing(&who, start, head["text"].as_str().map(String::from)),
                    "mute" => call.mute(&who, head["on"].as_bool().unwrap_or(false)),
                    "rename" => answer(json!({"sound": call.rename(&text("label"), &text("name"))}), Vec::new()),
                    _ => answer(json!({"voices": call.voiceprints()}), Vec::new()),
                }
            }
            "played" => drop(calls.get(&call).map(|call| call.played(&block))),
            "end_call" => match calls.remove(&call) {
                Some(call) => drop(thread::spawn(move || {
                    call.end();
                    answer(json!({"voices": call.voiceprints()}), Vec::new()); // (as they are in the end)
                })),
                None => answer(json!({}), Vec::new()),
            },
            "llm" => {
                let (llm, setup) = (llm.clone(), llm::Setup::from(&head["setup"]));
                let flag = |name: &str| head[name].as_bool().unwrap_or(false);
                let mode = head["mode"].as_str().unwrap_or("cpu").to_string();
                let (hold, on, if_idle) = (flag("hold"), flag("on"), flag("if_idle"));
                let what = head["do"].as_str().unwrap_or("").to_string();
                let _ = to_llm.send(Box::new(move || match what.as_str() {
                    "warm" => llm.warm(&setup, &mode, hold),
                    "release" => llm.release(),
                    "keep" => llm.keep(on),
                    "stop" => {
                        llm.stop(if_idle);
                        answer(json!({}), Vec::new());
                    }
                    "to_gpu" => answer(json!({"did": llm.to_gpu(&setup)}), Vec::new()),
                    "mode" => answer(json!({"mode": llm.mode()}), Vec::new()),
                    "gpu_ok" => answer(json!({"is": llm::gpu_ok(&setup)}), Vec::new()),
                    _ => answer(json!({"is": llm::gpu_present(&setup)}), Vec::new()),
                }));
            }
            "chat" | "tokens" | "fits" => {
                let (llm, setup) = (llm.clone(), llm::Setup::from(&head["setup"]));
                drop(thread::spawn(move || {
                    let text = |name: &str| head[name].as_str().unwrap_or("").to_string();
                    let (mode, max_tokens) = (text("mode"), head["max_tokens"].as_u64().unwrap_or(500));
                    let answered = match head["op"].as_str().unwrap_or("") {
                        "tokens" => llm.tokens(&setup, &mode, &text("text")).map(|n| json!({"tokens": n})),
                        "fits" => llm.fits(&setup, &mode, &text("system"), &text("user"), max_tokens).map(|fits| json!({"fits": fits})),
                        _ => {
                            let schema = Some(&head["schema"]).filter(|schema| !schema.is_null());
                            let timeout = std::time::Duration::from_secs_f64(head["timeout"].as_f64().unwrap_or(60.0));
                            let temperature = head["temperature"].as_f64().unwrap_or(0.0);
                            let hold = head["hold"].as_bool().unwrap_or(true);
                            llm.chat(&setup, &mode, &text("system"), &text("user"), max_tokens, temperature, schema, timeout, hold)
                                .map(|text| json!({"text": text}))
                        }
                    };
                    answer(
                        match answered {
                            Ok(head) => head,
                            Err(llm::Wrong::Server(why)) => json!({"error": why}),
                            Err(llm::Wrong::Cut(why)) => json!({"cut": why}),
                        },
                        Vec::new(),
                    );
                }));
            }
            // (for checking voices.rs's turns and by_word against what they were ported from)
            "turns" | "by_word" => drop(thread::spawn(move || {
                let models = models();
                let print = |sound: &[f32]| models.voiceprint(sound).iter().map(|x| *x as f64).collect::<Vec<f64>>();
                let numbers = |value: &Value| -> Vec<f64> { value.as_array().into_iter().flatten().filter_map(Value::as_f64).collect() };
                let narrow = head["narrow"].as_bool().unwrap_or(false);
                let samples = floats(&block);
                if head["op"] == "turns" {
                    return answer(json!({"turns": voices::turns(&samples, narrow, &print)}), Vec::new());
                }
                let words: Vec<(f64, String)> = head["words"].as_array().into_iter().flatten()
                    .map(|w| (w[0].as_f64().unwrap_or(0.0), w[1].as_str().unwrap_or("").to_string())).collect();
                let known: Vec<(usize, Vec<f64>)> = head["known"].as_array().into_iter().flatten()
                    .map(|k| (k[0].as_u64().unwrap_or(0) as usize, numbers(&k[1]))).collect();
                let parts = voices::by_word(&samples, &words, &known, narrow, &print);
                answer(json!({"parts": parts}), Vec::new());
            })),
            // (for checking echo.rs against what it was ported from: tests/test_echo.py)
            "echoes" => drop(thread::spawn(move || {
                let played = head["played"].as_u64().unwrap_or(0) as usize;
                let mut echo = echo::Echo::default();
                for chunk in block[..played].chunks(models::RATE / 5) {
                    echo.played(chunk); // (as the speakers' recorder passes it on)
                }
                let (heard, mut at, mut found) = (floats(&block[played..]), 0, Vec::new());
                for stretch in head["stretches"].as_array().into_iter().flatten() {
                    let length = stretch[1].as_u64().unwrap_or(0) as usize;
                    found.push(echo.echo(stretch[0].as_f64().unwrap_or(0.0), &heard[at..at + length]));
                    at += length;
                }
                answer(json!({"echoes": found}), Vec::new());
            })),
            "record" => {
                let strings = |value: &Value| -> Vec<String> {
                    value.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect()
                };
                let to = out.clone();
                let settings = record::Settings {
                    program: strings(&head["program"]),
                    path: head["path"].as_str().unwrap_or("").into(),
                    ear: ears.get(&ear).map(live::Ear::sender),
                    chunks: head["chunks"].as_bool().unwrap_or(false),
                    call: calls.get(&call).cloned(),
                    events: Box::new(move |event| {
                        let _ = to.send(match event {
                            record::Event::Audio(chunk) => Message { head: json!({"event": "audio", "rec": rec}), block: chunk },
                            record::Event::Lost(seconds) => Message { head: json!({"event": "lost", "rec": rec, "seconds": seconds}), block: Vec::new() },
                            record::Event::Sound => Message { head: json!({"event": "sound", "rec": rec}), block: Vec::new() },
                            record::Event::Gone => Message { head: json!({"event": "gone", "rec": rec}), block: Vec::new() },
                        });
                    }),
                };
                match record::start(settings) {
                    Ok(recording) => {
                        recordings.insert(rec, Arc::new(recording));
                        answer(json!({}), Vec::new());
                    }
                    Err(err) => answer(json!({"error": err.to_string()}), Vec::new()),
                }
            }
            "hush" => drop(recordings.get(&rec).map(|recording| recording.hush(head["on"].as_bool().unwrap_or(false)))),
            "stop" => match recordings.remove(&rec) {
                Some(recording) => drop(thread::spawn(move || {
                    recording.stop();
                    answer(json!({}), Vec::new());
                })),
                None => answer(json!({}), Vec::new()),
            },
            other => {
                log!("dictate-core: unknown request {other:?}");
                if !head["id"].is_null() {
                    answer(json!({"unknown": other}), Vec::new()); // (so whoever asked isn't left waiting)
                }
            }
        }
    }
    std::process::exit(0); // Dictate closed our input (or is gone): so are we, whatever's still being worked out
}
