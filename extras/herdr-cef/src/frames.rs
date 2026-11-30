//! Encodes frames off the UI thread: BGRA from CEF to a QOI file the mod's
//! `image()` loads. One frame per page in flight; newer paints wait and the
//! latest wins (see `browser::flush_frames`).

use std::{
    cell::RefCell,
    collections::HashSet,
    path::PathBuf,
    sync::mpsc::{Receiver, Sender, channel},
};

use serde_json::{Value, json};

/// How many earlier frames of a page stay on disk: the mod draws the newest
/// over the one before, so it never shows a gap while one loads.
const KEEP: u64 = 4;

pub struct Job {
    pub id: String,
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// Device pixels, BGRA, `width * height * 4` bytes.
    pub bgra: Vec<u8>,
    /// View size in CSS px, for the mod.
    pub view: (i32, i32),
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
                for job in inbox {
                    let event = encode(&dir, job);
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

fn encode(dir: &std::path::Path, job: Job) -> (String, Value) {
    let Job { id, seq, width, height, mut bgra, view } = job;
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let name = format!("{id}.{seq}.qoi");
    let event = match qoi::encode_to_vec(&bgra, width, height) {
        Ok(bytes) => {
            let tmp = dir.join(format!("{id}.{seq}.tmp"));
            let path = dir.join(&name);
            match std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &path)) {
                Ok(()) => json!({ "ev": "frame", "id": id, "file": name, "seq": seq, "width": view.0, "height": view.1 }),
                Err(error) => json!({ "ev": "error", "id": id, "message": format!("frame write: {error}") }),
            }
        }
        Err(error) => json!({ "ev": "error", "id": id, "message": format!("frame encode: {error}") }),
    };
    if seq >= KEEP {
        let _ = std::fs::remove_file(dir.join(format!("{id}.{}.qoi", seq - KEEP)));
    }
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
