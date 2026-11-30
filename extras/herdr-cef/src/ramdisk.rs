//! Frames live on a RAM disk (macOS), so a scrolling page never writes to the
//! SSD: `<state>/ram` is a small HFS+ volume in memory, and the mod's frames
//! folder is a symlink to it (Herdr's asset loader follows links). Detached
//! when the host quits; a leftover one is reused by the next start.

use std::{path::{Path, PathBuf}, process::Command};

/// 256 MB in 512-byte sectors; memory is only used as frames are written.
const SECTORS: u64 = 524_288;

pub struct RamDisk {
    device: Option<String>,
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn mounted_at(dir: &Path) -> bool {
    run("/sbin/mount", &[]).is_some_and(|m| m.lines().any(|l| l.contains(&format!(" on {} ", dir.display()))))
}

/// Points `frames` at a RAM disk under `state`. Returns None (and leaves
/// `frames` a plain folder) when that fails.
pub fn setup(state: &Path, frames: &Path) -> Option<RamDisk> {
    let mount = state.join("ram");
    std::fs::create_dir_all(&mount).ok()?;
    let mut device = None;
    if !mounted_at(&mount) {
        let dev = run("/usr/bin/hdiutil", &["attach", "-nobrowse", "-nomount", &format!("ram://{SECTORS}")])?
            .trim()
            .to_owned();
        let ok = run("/sbin/newfs_hfs", &["-v", "HerdrFrames", &dev]).is_some()
            && run("/usr/sbin/diskutil", &["mount", "nobrowse", "-mountPoint", &mount.to_string_lossy(), &dev]).is_some();
        if !ok {
            let _ = run("/usr/bin/hdiutil", &["detach", &dev, "-force"]);
            return None;
        }
        device = Some(dev);
    }
    link(frames, &mount).then_some(RamDisk { device })
}

fn link(frames: &Path, target: &Path) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(frames) {
        if meta.file_type().is_symlink() {
            if std::fs::read_link(frames).ok().as_deref() == Some(target) {
                return true;
            }
            let _ = std::fs::remove_file(frames);
        } else if meta.is_dir() {
            // Only our frame files live there.
            let _ = std::fs::remove_dir_all(frames);
        }
    }
    if let Some(parent) = frames.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::os::unix::fs::symlink(target, frames).is_ok()
}

impl RamDisk {
    pub fn detach(self, frames: &Path) {
        if let Some(dev) = self.device {
            let _ = std::fs::remove_file(frames);
            let _ = run("/usr/bin/hdiutil", &["detach", &dev, "-force"]);
        }
    }
}

#[allow(dead_code)]
pub fn mount_point(state: &Path) -> PathBuf {
    state.join("ram")
}
