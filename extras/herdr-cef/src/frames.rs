//! Encodes frames off the UI thread: BGRA from CEF to QOI files the mod's
//! `image()` loads. A frame is cut into horizontal strips; only strips CEF
//! repainted are sent, and they encode in parallel. One frame per page in
//! flight; newer paints wait and the latest wins (see `browser::flush_frames`).

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::mpsc::{Receiver, Sender, channel},
};

use serde_json::{Value, json};

/// Strips per frame.
pub const STRIPS: usize = 8;

/// How many versions of a strip stay on disk: the mod draws the newest over the
/// one before, so a strip still loading never shows a gap.
const KEEP: usize = 3;

pub struct Strip {
    pub index: usize,
    /// Device px.
    pub y: i32,
    pub height: i32,
    /// BGRA rows.
    pub bgra: Vec<u8>,
}

pub struct Job {
    pub id: String,
    pub seq: u64,
    /// Device px.
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    /// The mod should drop strips it has (a resize).
    pub full: bool,
    pub strips: Vec<Strip>,
}

pub struct Encoder {
    jobs: Sender<Job>,
    done: Receiver<(String, Value)>,
    busy: RefCell<HashSet<String>>,
}

impl Encoder {
    pub fn start(dir: PathBuf) -> Self {
        let (jobs, inbox) = channel::<Job>();
        let (outbox, done) = channel();
        std::thread::Builder::new()
            .name("frames".into())
            .spawn(move || {
                let mut kept: HashMap<(String, usize), VecDeque<String>> = HashMap::new();
                for job in inbox {
                    let event = encode(&dir, job, &mut kept);
                    if outbox.send(event).is_err() {
                        break;
                    }
                }
            })
            .expect("frame thread");
        Self { jobs, done, busy: RefCell::new(HashSet::new()) }
    }

    pub fn busy(&self, id: &str) -> bool {
        self.busy.borrow().contains(id)
    }

    pub fn submit(&self, job: Job) {
        self.busy.borrow_mut().insert(job.id.clone());
        let _ = self.jobs.send(job);
    }

    /// Frame events of finished jobs.
    pub fn finished(&self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while let Ok((id, event)) = self.done.try_recv() {
            self.busy.borrow_mut().remove(&id);
            out.push((id, event));
        }
        out
    }
}

fn encode(dir: &std::path::Path, job: Job, kept: &mut HashMap<(String, usize), VecDeque<String>>) -> (String, Value) {
    let Job { id, seq, width, height, scale, full, mut strips } = job;
    // Every strip at once, on its own core.
    let results: Vec<Result<(usize, i32, i32, String), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = strips
            .iter_mut()
            .map(|strip| {
                let name = format!("{id}.{seq}.{}.qoi", strip.index);
                let path = dir.join(&name);
                let tmp = dir.join(format!("{id}.{seq}.{}.tmp", strip.index));
                scope.spawn(move || {
                    for px in strip.bgra.chunks_exact_mut(4) {
                        px.swap(0, 2);
                        px[3] = 255;
                    }
                    let bytes = qoi::encode_to_vec(&strip.bgra, width, strip.height as u32).map_err(|e| e.to_string())?;
                    std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| e.to_string())?;
                    Ok((strip.index, strip.y, strip.height, name))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("encoder panicked".into()))).collect()
    });
    let mut list = Vec::new();
    for result in results {
        match result {
            Ok((index, y, h, name)) => {
                let versions = kept.entry((id.clone(), index)).or_default();
                versions.push_back(name.clone());
                while versions.len() > KEEP {
                    if let Some(old) = versions.pop_front() {
                        let _ = std::fs::remove_file(dir.join(old));
                    }
                }
                list.push(json!({ "i": index, "file": name, "y": y as f32 / scale, "h": h as f32 / scale }));
            }
            Err(message) => return (id.clone(), json!({ "ev": "error", "id": id, "message": format!("frame: {message}") })),
        }
    }
    let event = json!({
        "ev": "frame", "id": id, "seq": seq, "full": full, "count": STRIPS,
        "width": width as f32 / scale, "height": height as f32 / scale, "strips": list,
    });
    (id, event)
}

/// Removes every frame file of a page.
pub fn forget(dir: &std::path::Path, id: &str) {
    let prefix = format!("{id}.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}
