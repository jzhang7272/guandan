//! Saves finished deals to disk (GAME_RECORDING_SPEC.md §4), on a thread of
//! its own, so a slow or full disk never holds up a game.
//!
//! One file per month, `deals-2027-01.jsonl`, one deal per line. The file is
//! opened again for every deal, so files can be moved away or deleted while
//! the server runs.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};

use super::record::DealRecord;

/// Deals waiting to be written. More than this means the disk is stuck, and
/// new ones are dropped.
const QUEUE: usize = 64;

/// The Rooms' end: hands deals to the writer thread without waiting.
#[derive(Clone, Debug)]
pub struct Recorder {
    queue: SyncSender<Box<DealRecord>>,
}

/// Both in bytes. Over either, nothing is written until there's room again.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most the recordings may take up.
    pub max_total: u64,
    /// How much of the disk must stay free.
    pub min_free: u64,
}

impl Recorder {
    /// Creates the folder if needed and starts the writer thread. Fails if
    /// the folder can't be written to.
    pub fn start(dir: PathBuf, limits: Limits) -> io::Result<Recorder> {
        let mut writer = Writer {
            dir,
            limits,
            free_space,
            paused: false,
        };
        writer.check()?;
        let (queue, deals) = mpsc::sync_channel::<Box<DealRecord>>(QUEUE);
        std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                for deal in deals {
                    if let Err(error) = writer.write(&deal) {
                        tracing::error!(%error, "a finished deal couldn't be saved");
                    }
                }
            })?;
        Ok(Recorder { queue })
    }

    pub fn save(&self, deal: DealRecord) {
        match self.queue.try_send(Box::new(deal)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::warn!("the disk is too slow: a finished deal wasn't saved");
            }
            Err(TrySendError::Disconnected(_)) => {
                tracing::error!("the recorder has stopped: a finished deal wasn't saved");
            }
        }
    }

    /// Test-only: deals arrive at the receiver instead of a file.
    #[cfg(test)]
    pub fn to_channel(size: usize) -> (Recorder, mpsc::Receiver<Box<DealRecord>>) {
        let (queue, deals) = mpsc::sync_channel(size);
        (Recorder { queue }, deals)
    }
}

struct Writer {
    dir: PathBuf,
    limits: Limits,
    /// Free bytes on the folder's disk; replaced in tests.
    free_space: fn(&Path) -> io::Result<u64>,
    /// Over a limit (logged once, when it starts).
    paused: bool,
}

impl Writer {
    /// Whether the folder can be used: creates it and a file in it.
    fn check(&mut self) -> io::Result<()> {
        create_private_dir(&self.dir)?;
        let probe = self.dir.join(".write-test");
        open_private(&probe)?;
        fs::remove_file(&probe)?;
        (self.free_space)(&self.dir)?;
        Ok(())
    }

    fn write(&mut self, deal: &DealRecord) -> io::Result<()> {
        let mut line = serde_json::to_vec(deal)?;
        line.push(b'\n');
        create_private_dir(&self.dir)?;

        let total = self.total()? + line.len() as u64;
        let free = (self.free_space)(&self.dir)?;
        let over = total > self.limits.max_total || free < self.limits.min_free;
        if over != self.paused {
            self.paused = over;
            if over {
                tracing::warn!(total, free, "recording paused: over its space limits");
            } else {
                tracing::info!("recording resumed");
            }
        }
        if over {
            return Ok(());
        }

        let month = deal.day.get(..7).unwrap_or("unknown");
        let mut file = open_private(&self.dir.join(format!("deals-{month}.jsonl")))?;
        if cut_off(&mut file)? {
            // The last write never finished (a crash or a full disk). End
            // that line, so only that deal is lost.
            line.insert(0, b'\n');
        }
        file.write_all(&line)
    }

    /// Bytes of recordings in the folder.
    fn total(&self) -> io::Result<u64> {
        let mut total = 0;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|e| e == "jsonl") {
                total += entry.metadata()?.len();
            }
        }
        Ok(total)
    }
}

/// Whether the file has text but doesn't end in a newline.
fn cut_off(file: &mut File) -> io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

/// Only the server's own user can open what it creates.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

fn open_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(unix)]
fn free_space(dir: &Path) -> io::Result<u64> {
    let disk = rustix::fs::statvfs(dir)?;
    Ok(disk.f_bavail * disk.f_frsize)
}

/// Not checked on other systems.
#[cfg(not(unix))]
fn free_space(_dir: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::super::record::tests::sample;
    use super::*;

    const ROOMY: Limits = Limits {
        max_total: 1 << 30,
        min_free: 1000,
    };

    /// A folder of its own for one test, removed at the end.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = format!("guandan-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(dir);
            let _ = fs::remove_dir_all(&dir);
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn writer(dir: &TempDir, limits: Limits) -> Writer {
        Writer {
            dir: dir.0.clone(),
            limits,
            free_space: |_| Ok(5000),
            paused: false,
        }
    }

    fn deal(month: &str) -> DealRecord {
        let mut deal = sample(1, 5).remove(0);
        deal.day = format!("{month}-15");
        deal
    }

    fn lines(dir: &TempDir, month: &str) -> Vec<String> {
        fs::read_to_string(dir.0.join(format!("deals-{month}.jsonl")))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn one_line_per_deal_and_one_file_per_month() {
        let dir = TempDir::new("months");
        let mut w = writer(&dir, ROOMY);
        for month in ["2027-01", "2027-01", "2027-02"] {
            w.write(&deal(month)).unwrap();
        }
        assert_eq!(lines(&dir, "2027-01").len(), 2);
        let february = lines(&dir, "2027-02");
        assert_eq!(february.len(), 1);
        let back: DealRecord = serde_json::from_str(&february[0]).unwrap();
        assert_eq!(back, deal("2027-02"));
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_the_recordings() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("private");
        writer(&dir, ROOMY).write(&deal("2027-01")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.0), 0o700);
        assert_eq!(mode(&dir.0.join("deals-2027-01.jsonl")), 0o600);
    }

    #[test]
    fn a_cut_off_line_spoils_only_itself() {
        let dir = TempDir::new("cut-off");
        let mut w = writer(&dir, ROOMY);
        w.write(&deal("2027-01")).unwrap();
        let path = dir.0.join("deals-2027-01.jsonl");
        open_private(&path)
            .unwrap()
            .write_all(b"{\"v\":1,")
            .unwrap();
        w.write(&deal("2027-01")).unwrap();
        let good: Vec<bool> = lines(&dir, "2027-01")
            .iter()
            .map(|line| serde_json::from_str::<DealRecord>(line).is_ok())
            .collect();
        assert_eq!(good, [true, false, true]);
    }

    #[test]
    fn both_limits_pause_and_resume() {
        let dir = TempDir::new("limits");
        let mut w = writer(&dir, ROOMY);
        w.write(&deal("2027-01")).unwrap();

        w.limits.max_total = 100;
        w.write(&deal("2027-01")).unwrap();
        assert!(w.paused);
        assert_eq!(lines(&dir, "2027-01").len(), 1);
        w.limits = ROOMY;

        w.free_space = |_| Ok(999);
        w.write(&deal("2027-01")).unwrap();
        assert!(w.paused);
        assert_eq!(lines(&dir, "2027-01").len(), 1);

        w.free_space = |_| Ok(1000);
        w.write(&deal("2027-01")).unwrap();
        assert!(!w.paused);
        assert_eq!(lines(&dir, "2027-01").len(), 2);
    }

    /// The real thread and the real free-space check.
    #[test]
    fn the_thread_writes_and_a_bad_folder_is_refused() {
        let dir = TempDir::new("thread");
        let recorder = Recorder::start(dir.0.clone(), ROOMY).unwrap();
        recorder.save(deal("2027-01"));
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while lines(&dir, "2027-01").is_empty() {
            assert!(std::time::Instant::now() < give_up, "nothing was written");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let inside_a_file = dir.0.join("deals-2027-01.jsonl").join("folder");
        assert!(Recorder::start(inside_a_file, ROOMY).is_err());
    }

    /// A stuck disk loses deals, but never blocks.
    #[test]
    fn a_full_queue_drops_the_deal() {
        let (recorder, deals) = Recorder::to_channel(1);
        recorder.save(deal("2027-01"));
        recorder.save(deal("2027-02"));
        assert_eq!(deals.try_iter().count(), 1);
        drop(deals);
        recorder.save(deal("2027-03"));
    }
}
