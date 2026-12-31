//! The process that one player's bot runs in, and what it says to the server.
//!
//! A bot can fill its memory in a single step that nothing inside V8 can stop, and V8 ends its
//! whole process when it cannot have what it asks for. So every bot has a process of its own that
//! may die, with a limit on its memory, and the server only ever talks to it through two pipes.

use crate::v8_host::{init_v8, BotStart, RawRun, StopHandle, V8BotRunner, WorldFacts};
use engine::runner::CodeModule;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use util::jsstr::JsStr;

/// More than any honest message; a longer one means that the other side is broken.
const MESSAGE_LIMIT: usize = 1 << 30;
/// The largest answer: orders and console in UTF-8, and `Memory` in UTF-16.
pub const ANSWER_LIMIT: usize = 64 << 20;

pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(body)?;
    w.flush()
}

pub fn read_message(r: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

/// Builds a message out of parts, each with its length in front.
#[derive(Default)]
pub struct Parts(pub Vec<u8>);

impl Parts {
    pub fn number(&mut self, n: u64) -> &mut Self {
        self.0.extend(n.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.number(b.len() as u64).0.extend(b);
        self
    }

    /// Keeps every character, also those that are not valid Unicode.
    pub fn js_text(&mut self, s: &JsStr) -> &mut Self {
        match s {
            JsStr::Latin1(b) => self.number(1).bytes(b),
            JsStr::Utf16(u) => {
                let bytes: Vec<u8> = u.iter().flat_map(|c| c.to_le_bytes()).collect();
                self.number(2).bytes(&bytes)
            }
        }
    }
}

/// Takes a message apart again. Everything is `None` once the message does not fit.
pub struct PartsReader<'a>(pub &'a [u8]);

impl<'a> PartsReader<'a> {
    pub fn number(&mut self) -> Option<u64> {
        let (head, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        Some(u64::from_le_bytes(*head))
    }

    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.number()?).ok()?;
        let (part, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(part)
    }

    pub fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    pub fn js_text(&mut self) -> Option<JsStr> {
        let wide = self.number()? == 2;
        let bytes = self.bytes()?;
        Some(if wide {
            JsStr::from_utf16(bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
        } else {
            JsStr::from_latin1(bytes.to_vec())
        })
    }
}

/// The first message to a bot's process.
pub fn start_message(api_bundle: &str, facts: &WorldFacts, start: &BotStart, fast_js: bool) -> Vec<u8> {
    let mut m = Parts::default();
    m.number(start.heap_limit_bytes as u64).number(fast_js as u64);
    m.bytes(api_bundle.as_bytes()).bytes(facts.accessible_json.as_bytes()).bytes(facts.terrain_json.as_bytes());
    m.bytes(start.shard_name.as_bytes()).js_text(start.memory).js_text(start.inter_shard_memory);
    m.number(start.segments.len() as u64);
    for (id, text) in start.segments {
        m.number(*id as u64).js_text(text);
    }
    m.number(start.code.len() as u64);
    for (name, module) in start.code {
        let (CodeModule::Text(text) | CodeModule::Binary(text)) = module;
        let binary = matches!(module, CodeModule::Binary(_));
        m.bytes(name.as_bytes()).number(binary as u64).bytes(text.as_bytes());
    }
    m.0
}

struct Start {
    heap_limit_bytes: usize,
    fast_js: bool,
    api_bundle: String,
    facts: WorldFacts,
    shard_name: String,
    memory: JsStr,
    inter_shard_memory: JsStr,
    segments: HashMap<u8, JsStr>,
    code: HashMap<String, CodeModule>,
}

fn read_start(message: &[u8]) -> Option<Start> {
    let m = &mut PartsReader(message);
    let mut start = Start {
        heap_limit_bytes: m.number()? as usize,
        fast_js: m.number()? == 1,
        api_bundle: m.text()?,
        facts: WorldFacts::from_json(m.text()?, m.text()?)?,
        shard_name: m.text()?,
        memory: m.js_text()?,
        inter_shard_memory: m.js_text()?,
        segments: HashMap::new(),
        code: HashMap::new(),
    };
    for _ in 0..m.number()? {
        start.segments.insert(m.number()? as u8, m.js_text()?);
    }
    for _ in 0..m.number()? {
        let (name, binary, text) = (m.text()?, m.number()? == 1, m.text()?);
        start.code.insert(name, if binary { CodeModule::Binary(text) } else { CodeModule::Text(text) });
    }
    Some(start)
}

fn run_message(run: &RawRun) -> Vec<u8> {
    let mut m = Parts::default();
    m.number(run.terminated as u64).number(run.out_of_memory as u64).number(run.ns_billed);
    m.bytes(run.error.as_deref().unwrap_or("").as_bytes()).bytes(run.result.as_bytes());
    m.number(run.memory.is_some() as u64);
    if let Some(memory) = &run.memory {
        m.js_text(memory);
    }
    m.number(run.drawings.len() as u64);
    for (place, text) in &run.drawings {
        m.bytes(place.as_bytes()).bytes(text.as_bytes());
    }
    m.0
}

pub fn read_run_message(message: &[u8]) -> Option<RawRun> {
    let m = &mut PartsReader(message);
    let mut run = RawRun {
        terminated: m.number()? == 1,
        out_of_memory: m.number()? == 1,
        ns_billed: m.number()?,
        error: Some(m.text()?).filter(|e| !e.is_empty()),
        result: m.text()?,
        memory: if m.number()? == 1 { Some(m.js_text()?) } else { None },
        drawings: Vec::new(),
    };
    for _ in 0..m.number()? {
        run.drawings.push((m.text()?, m.text()?));
    }
    Some(run)
}

/// The whole life of a bot's process. It ends when the server closes the pipe.
///
/// In: the start, then for each tick the time it may take in milliseconds, the tick data, and the places of which
/// somebody wants to see the drawings.
/// Out: an empty message or an error for the start, then one answer for each tick.
pub fn main() {
    let (mut stdin, mut stdout) = (io::stdin().lock(), io::stdout().lock());
    let Some(start) = read_message(&mut stdin, MESSAGE_LIMIT).ok().as_deref().and_then(read_start) else {
        return;
    };
    // Twice the heap, because a bot may go over once to come to a halt, its buffers, and what V8 needs, most of
    // all to compile large WebAssembly. What this process holds already comes on top: the allocator sets aside
    // a gigabyte at once, which counts in full and is hardly used.
    util::sys::limit_own_memory(util::sys::own_memory() + 3 * start.heap_limit_bytes as u64 + (1 << 30));
    // When the computer or the container runs out of memory all the same, a bot goes and not the server.
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    init_v8(1);
    let (ticks, tick_rx) = channel::<(String, Vec<String>)>();
    let (run_tx, runs) = channel::<RawRun>();
    let (ready_tx, ready) = channel();
    // V8 ties an isolate to the stack it was made on, and this one can be large.
    let bot = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || run_bot(start, ready_tx, tick_rx, run_tx));
    let started = bot.map_err(|e| e.to_string()).and_then(|_| ready.recv().map_err(|e| e.to_string())?);
    let stop = match started {
        Ok(stop) => stop,
        Err(e) => {
            let _ = write_message(&mut stdout, e.as_bytes());
            return;
        }
    };
    if write_message(&mut stdout, b"").is_err() {
        return;
    }
    while let Ok(message) = read_message(&mut stdin, MESSAGE_LIMIT) {
        let m = &mut PartsReader(&message);
        let (Some(limit_ms), Some(data)) = (m.number(), m.text()) else { return };
        let Some(places) = m.number().and_then(|n| (0..n).map(|_| m.text()).collect()) else { return };
        if ticks.send((data, places)).is_err() {
            return;
        }
        let mut run = runs.recv_timeout(Duration::from_millis(limit_ms));
        if matches!(run, Err(RecvTimeoutError::Timeout)) {
            stop.stop();
            // The server ends this process when it takes too long.
            run = runs.recv().map_err(|_| RecvTimeoutError::Disconnected);
        }
        let Ok(run) = run else { return };
        if write_message(&mut stdout, &run_message(&run)).is_err() {
            return;
        }
    }
}

fn run_bot(start: Start, ready: Sender<Result<StopHandle, String>>, ticks: Receiver<(String, Vec<String>)>, runs: Sender<RawRun>) {
    let bot = BotStart {
        code: &start.code,
        shard_name: &start.shard_name,
        memory: &start.memory,
        segments: &start.segments,
        inter_shard_memory: &start.inter_shard_memory,
        heap_limit_bytes: start.heap_limit_bytes,
    };
    let mut runner = match V8BotRunner::start(&start.api_bundle, &start.facts, &bot) {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    runner.set_fast_js(start.fast_js);
    drop(start);
    if ready.send(Ok(runner.stop_handle())).is_err() {
        return;
    }
    while let Ok((data, places)) = ticks.recv() {
        if runs.send(runner.run_raw(&data, &places)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_arrives_as_it_was_sent() {
        let run = RawRun {
            terminated: false,
            out_of_memory: true,
            ns_billed: 7,
            error: Some("oops".into()),
            result: "{\"é\":1}".into(),
            memory: Some(JsStr::from_utf16(vec![0x20ac, 0xd800, 0x41])),
            drawings: vec![("".into(), "{\"t\":\"é\"}\n".into()), ("map".into(), "x".into())],
        };
        let message = run_message(&run);
        assert_eq!(read_run_message(&message), Some(run));
        for cut in 0..message.len() {
            assert_eq!(read_run_message(&message[..cut]), None, "cut at {cut}");
        }
    }
}
