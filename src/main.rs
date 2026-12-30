//! Experiment: repairs weak sectors of one WD My Passport: writes zeros in large blocks and lets the disk replace what it cannot write.
//! Usage: wd-remap.exe <from GB> <to GB>   (1 GB = 1000 MB, the same numbers as in Victoria)
#![cfg_attr(not(windows), allow(dead_code))]
#[cfg(windows)]
mod device;
mod remap;

fn gb(sector: u64) -> f64 {
    sector as f64 * 512.0 / 1e9
}

#[cfg(windows)]
fn minutes(start: std::time::Instant) -> String {
    let seconds = start.elapsed().as_secs();
    format!("{:>3}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(windows)]
fn main() {
    let result = run();
    if let Err(text) = &result {
        log(&format!("STOP: {text}"));
    }
    println!("\nPress Enter to close this window.");
    let _ = std::io::stdin().read_line(&mut String::new());
    std::process::exit(result.is_err() as i32);
}

#[cfg(windows)]
fn log(line: &str) {
    use std::io::Write;
    println!("\r{line:<100}");
    let path = std::env::current_exe().unwrap_or_default().with_extension("log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

#[cfg(windows)]
fn run() -> Result<(), String> {
    use remap::{check, trim, write_pass, Lost, State, MB};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    let numbers: Vec<f64> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let &[from, to] = numbers.as_slice() else { return Err("usage: wd-remap.exe <from GB> <to GB>".into()) };
    let sector = |gb: f64| (gb * 1e9 / 512.0) as u64 / MB * MB;
    let (from, to) = (sector(from).max(MB), sector(to).min(device::SECTORS));
    if from >= to {
        return Err("the second number must be bigger than the first".into());
    }
    let mut disk = device::Passport::open()?;
    let hangs = |reason| format!("the disk does not answer ({reason}). Please re-plug it and start again");
    let health = disk.health().map_err(hangs)?;
    if !disk.is_empty().map_err(hangs)? {
        return Err("the disk is not empty. This program deletes everything, so it starts only after \"clean\" in diskpart".into());
    }
    disk.settle().map_err(hangs)?;
    disk.be_patient();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let clock = Instant::now();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let quiet = clock.elapsed().as_secs() - LAST.load(Relaxed);
        if quiet >= 5 {
            print!("\rthe disk works on a bad place since {quiet} s, please wait. Do not unplug it      ");
            let _ = std::io::stdout().flush();
        }
    });
    log(&format!(
        "from {:.2} to {:.2} GB. Replaced sectors: {}, waiting: {}, spare value {} (140 is the end)",
        gb(from),
        gb(to),
        health.replaced,
        health.waiting,
        health.spare_value
    ));

    let lost = |l: Lost| {
        format!(
            "the disk does not answer at {:.3} GB ({}). Re-plug it, then go on with: wd-remap.exe {:.2} {:.2}",
            gb(l.sector),
            l.reason,
            gb(l.sector),
            gb(to)
        )
    };
    let (start, mut slow, mut dead) = (Instant::now(), 0, 0);
    let map = write_pass(&mut disk, from, to, |at, time, state| {
        LAST.store(clock.elapsed().as_secs(), Relaxed);
        match state {
            State::Good => (),
            State::Repaired => {
                slow += 1;
                log(&format!("up to {:.3} GB: repaired, {:.0} s", gb(at), time.as_secs_f64()));
            }
            State::Dead => {
                dead += 1;
                log(&format!("{:.3} GB: nearly all sectors are bad here, leaving a part out", gb(at)));
            }
        }
        let speed = (at - from) as f64 * 512.0 / 1e6 / start.elapsed().as_secs_f64();
        log(&format!(
            "{} written up to {:.2} GB, {speed:.0} MB/s on average, repaired places: {slow}, left out: {dead}",
            minutes(start),
            gb(at)
        ));
    })
    .map_err(lost)?;
    log(&format!("writing took {:.0} s, repaired places: {slow}, left out: {dead}", start.elapsed().as_secs_f64()));
    let map = trim(&mut disk, map).map_err(lost)?;

    let (reading, mut shown) = (Instant::now(), Instant::now());
    let weak = check(&mut disk, &map, |at| {
        LAST.store(clock.elapsed().as_secs(), Relaxed);
        if shown.elapsed() >= Duration::from_secs(10) {
            log(&format!("{} read up to {:.2} GB", minutes(start), gb(at)));
            shown = Instant::now();
        }
    })
    .map_err(lost)?;
    log(&format!("reading took {:.0} s, places that stay weak: {}", reading.elapsed().as_secs_f64(), weak.len()));
    weak.iter().take(20).for_each(|&at| log(&format!("  weak: {:.3} GB", gb(at))));
    map.iter()
        .filter(|part| part.state == State::Dead)
        .for_each(|part| log(&format!("  DEAD: {:.3} to {:.3} GB (sectors {} to {})", gb(part.from), gb(part.to), part.from, part.to)));
    let health = disk.health()?;
    log(&format!(
        "Replaced sectors: {}, waiting: {}, spare value {} (140 is the end)",
        health.replaced, health.waiting, health.spare_value
    ));
    log("DONE");
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    println!("This program runs on Windows only.");
}
