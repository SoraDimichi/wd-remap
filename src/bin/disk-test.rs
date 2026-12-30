//! Tests the free space of a drive: fills it with data that depends on the position, reads everything back and compares.
//! Same idea as f3write and f3read in flakyflash, plus the time: a place that needs more than 2 seconds is tested again at the end, and it is bad when it is slow again.
//! Usage: disk-test <new folder on the drive> [most GB to write]
//! Good test files are deleted at the end. Files with a bad place stay, so nothing else is stored there.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::Instant;

const CHUNK: usize = 4 << 20;
const FILE: u64 = 1 << 30;
const SLOW_MS: u128 = 2000;

/// 4 MB that start at a multiple of 4096, as direct access to a disk needs it.
struct Buffer {
    memory: Vec<u8>,
    start: usize,
}

impl Buffer {
    fn new() -> Buffer {
        let memory = vec![0; CHUNK + 4096];
        let start = memory.as_ptr().align_offset(4096);
        Buffer { memory, start }
    }
    fn data(&mut self) -> &mut [u8] {
        &mut self.memory[self.start..][..CHUNK]
    }
}

/// Fills the block with numbers that exist only at this position of this file.
fn fill(data: &mut [u8], file: u64, offset: u64) {
    data.as_chunks_mut::<8>().0.iter_mut().enumerate().for_each(|(i, word)| {
        let mut x = (file << 34 | (offset / 8 + i as u64)).wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        word.copy_from_slice(&(x ^ (x >> 31)).to_le_bytes());
    });
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    New,
    Read,
    Again,
}

fn open(path: &Path, mode: Mode) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(mode != Mode::New).write(mode != Mode::Read).create_new(mode == Mode::New);
    #[cfg(target_os = "linux")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_DIRECT); // past the memory of Linux, straight to the disk
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0xA000_0000); // past the memory of Windows, straight to the disk
    options.open(path)
}

struct Log {
    start: Instant,
    last: Instant,
}

impl Log {
    fn say(&mut self, text: &str) {
        let s = self.start.elapsed().as_secs();
        println!("{:>3}:{:02}  {text}", s / 60, s % 60);
    }
    fn sometimes(&mut self, text: impl Fn() -> String) {
        if self.last.elapsed().as_secs() >= 15 {
            self.last = Instant::now();
            self.say(&text());
        }
    }
}

/// Writes and reads one slow place again. Some disks take a short break from time to time, and that is not a bad place.
fn slow_again(path: &Path, n: u64, at: u64, buffer: &mut Buffer, back: &mut Buffer) -> std::io::Result<bool> {
    let mut file = open(path, Mode::Again)?;
    fill(buffer.data(), n, at);
    file.seek(SeekFrom::Start(at))?;
    let begin = Instant::now();
    file.write_all(buffer.data())?;
    let write_ms = begin.elapsed().as_millis();
    file.seek(SeekFrom::Start(at))?;
    let begin = Instant::now();
    file.read_exact(back.data())?;
    Ok(write_ms >= SLOW_MS || begin.elapsed().as_millis() >= SLOW_MS || back.data() != buffer.data())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(folder) = args.first().map(PathBuf::from) else {
        eprintln!("usage: disk-test <new folder on the drive> [most GB to write]");
        exit(2);
    };
    let most = match args.get(1).map(|a| a.parse::<f64>()) {
        None => u64::MAX,
        Some(Ok(gb)) if gb > 0.0 => (gb * FILE as f64) as u64 / CHUNK as u64 * CHUNK as u64,
        Some(_) => {
            eprintln!("STOP: the second value must be a number of GB");
            exit(2);
        }
    };
    if let Err(e) = fs::create_dir(&folder) {
        eprintln!("STOP: {} must be a new folder: {e}", folder.display());
        exit(1);
    }
    let mut log = Log { start: Instant::now(), last: Instant::now() };
    let bad = test(&folder, most, &mut log);
    if bad == 0 {
        let _ = fs::remove_dir(&folder);
    }
    log.say(if bad == 0 { "DONE: every place is good" } else { "DONE: there are bad places, their files stay on the drive" });
    exit(i32::from(bad > 0));
}

/// Returns the number of files with a bad place.
fn test(folder: &Path, most: u64, log: &mut Log) -> usize {
    let mut buffer = Buffer::new();
    let mut back = Buffer::new();
    let mut files: Vec<(PathBuf, u64, bool)> = Vec::new();
    let mut slow: Vec<(usize, u64)> = Vec::new();
    let (mut total, mut full) = (0, false);
    while !full && total < most {
        let n = files.len() as u64;
        let path = folder.join(format!("test-{n:04}.bin"));
        let mut file = match open(&path, Mode::New) {
            Ok(file) => file,
            Err(e) => {
                log.say(&format!("no more files: {e}"));
                break;
            }
        };
        let (mut size, mut is_bad) = (0, false);
        while size < FILE && total < most {
            fill(buffer.data(), n, size);
            let begin = Instant::now();
            if let Err(e) = file.write_all(buffer.data()) {
                full = true;
                if e.raw_os_error() != Some(if cfg!(windows) { 112 } else { 28 }) {
                    is_bad = true;
                    log.say(&format!("BAD {} at {} MB: cannot write, {e}", path.display(), size >> 20));
                }
                break;
            }
            let ms = begin.elapsed().as_millis();
            if ms >= SLOW_MS {
                slow.push((n as usize, size));
                log.say(&format!("slow {} at {} MB: writing needed {ms} ms", path.display(), size >> 20));
            }
            size += CHUNK as u64;
            total += CHUNK as u64;
            let speed = total as f64 / 1e6 / log.start.elapsed().as_secs_f64();
            log.sometimes(|| format!("written {:.1} GB, {speed:.0} MB/s", total as f64 / FILE as f64));
        }
        files.push((path, size, is_bad));
    }
    log.say(&format!("WRITTEN {:.1} GB in {} files, now reading everything back", total as f64 / FILE as f64, files.len()));
    let (start, mut done) = (Instant::now(), 0);
    for (n, (path, size, is_bad)) in files.iter_mut().enumerate() {
        let Ok(mut file) = open(path, Mode::Read) else {
            *is_bad = true;
            log.say(&format!("BAD {}: cannot open", path.display()));
            continue;
        };
        for at in (0..*size).step_by(CHUNK) {
            let begin = Instant::now();
            let answer = file.read_exact(back.data());
            let ms = begin.elapsed().as_millis();
            fill(buffer.data(), n as u64, at);
            let problem = match answer {
                Err(e) => format!("cannot read, {e}"),
                Ok(()) if back.data() != buffer.data() => "wrong data".into(),
                Ok(()) if ms >= SLOW_MS => {
                    slow.push((n, at));
                    log.say(&format!("slow {} at {} MB: reading needed {ms} ms", path.display(), at >> 20));
                    String::new()
                }
                Ok(()) => String::new(),
            };
            if !problem.is_empty() {
                *is_bad = true;
                log.say(&format!("BAD {} at {} MB: {problem}", path.display(), at >> 20));
                if problem.starts_with("cannot") {
                    break;
                }
            }
            done += CHUNK as u64;
            let speed = done as f64 / 1e6 / start.elapsed().as_secs_f64();
            log.sometimes(|| {
                format!("read back {:.1} of {:.1} GB, {speed:.0} MB/s", done as f64 / FILE as f64, total as f64 / FILE as f64)
            });
        }
    }
    slow.sort_unstable();
    slow.dedup();
    for &(n, at) in &slow {
        let (path, _, is_bad) = &mut files[n];
        if !*is_bad && slow_again(path, n as u64, at, &mut buffer, &mut back).unwrap_or(true) {
            *is_bad = true;
            log.say(&format!("BAD {} at {} MB: slow again", path.display(), at >> 20));
        }
    }
    files.iter().filter(|(_, _, is_bad)| !is_bad).for_each(|(path, _, _)| {
        let _ = fs::remove_file(path);
    });
    let bad = files.iter().filter(|(_, _, is_bad)| *is_bad).count();
    log.say(&format!("READ {:.1} GB, files with a bad place: {bad}", done as f64 / FILE as f64));
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_position_has_other_data() {
        let (mut a, mut b, mut c) = (vec![0; 4096], vec![0; 4096], vec![0; 4096]);
        fill(&mut a, 0, 0);
        fill(&mut b, 0, 4096);
        fill(&mut c, 1, 0);
        assert!(a != b && a != c && b != c && a[..8] != a[8..16]);
        fill(&mut b, 0, 0);
        assert_eq!(a, b);
    }
}
