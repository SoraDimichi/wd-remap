//! Decides where to write. It knows nothing about the real disk, so the tests can use a pretended one.
use std::time::Duration;

pub const MB: u64 = 2048; // sectors of 512 bytes
const CHUNK: u64 = 128 * MB; // a flush needs about 1 second, so one flush has to be enough for many MB
const TINY: u64 = 8; // one real sector of 4096 bytes
const BAD_SCOUTS: u64 = 3;
const FIRST_JUMP: u64 = 16 * MB;
const MAX_JUMP: u64 = 1024 * MB;
const SLOW: Duration = Duration::from_millis(1000);
/// The answer for a place that the disk refuses to read or write.
pub const REFUSED: Duration = Duration::from_secs(3600);

/// An error means that the disk is gone. A bad place is not an error, it only needs a lot of time.
pub trait Device {
    /// Writes zeros and waits until they are on the platter.
    fn rewrite(&mut self, sector: u64, count: u64) -> Result<Duration, String>;
    fn read(&mut self, sector: u64, count: u64) -> Result<Duration, String>;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Good,
    Repaired,
    Dead,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Part {
    pub from: u64,
    pub to: u64,
    pub state: State,
}

/// The disk stopped answering at this sector.
#[derive(Debug)]
pub struct Lost {
    pub sector: u64,
    pub reason: String,
}

fn at_sector<T>(sector: u64, answer: Result<T, String>) -> Result<T, Lost> {
    answer.map_err(|reason| Lost { sector, reason })
}

fn add(map: &mut Vec<Part>, from: u64, to: u64, state: State) {
    if let Some(last) = map.last_mut().filter(|last| last.state == state && last.to == from) {
        last.to = to;
        return;
    }
    map.push(Part { from, to, state });
}

/// Reads one real sector in every MB. Returns how far it is safe to write, and whether a dead place starts there.
fn scout(disk: &mut impl Device, from: u64, to: u64) -> Result<(u64, bool), Lost> {
    let mut bad = 0;
    for at in (from..to).step_by(MB as usize) {
        let time = at_sector(at, disk.read(at, TINY.min(to - at)))?;
        bad = if time < SLOW { 0 } else { bad + 1 };
        if bad == BAD_SCOUTS {
            return Ok((at - (BAD_SCOUTS - 1) * MB, true));
        }
    }
    Ok((to - bad * MB.min(to - from), false))
}

fn write_part(disk: &mut impl Device, map: &mut Vec<Part>, from: u64, to: u64) -> Result<Duration, Lost> {
    let time = at_sector(from, disk.rewrite(from, to - from))?;
    if time < REFUSED {
        let normal = Duration::from_secs(2 + (to - from) / MB / 20);
        add(map, from, to, if time < normal { State::Good } else { State::Repaired });
        return Ok(time);
    }
    for at in (from..to).step_by(MB as usize) {
        let end = (at + MB).min(to);
        let refused = at_sector(at, disk.rewrite(at, end - at))? >= REFUSED;
        add(map, at, end, if refused { State::Dead } else { State::Repaired });
    }
    Ok(time)
}

/// Writes from start to end. Where all sectors are bad it leaves a part out, each time a bigger one.
pub fn write_pass(disk: &mut impl Device, from: u64, to: u64, mut progress: impl FnMut(u64, Duration, State)) -> Result<Vec<Part>, Lost> {
    let (mut map, mut at, mut jump) = (Vec::new(), from, FIRST_JUMP);
    while at < to {
        let end = (at + CHUNK).min(to);
        let (safe, dead) = scout(disk, at, end)?;
        let safe = if end == to && !dead { to } else { safe };
        if safe > at {
            let time = write_part(disk, &mut map, at, safe)?;
            progress(safe, time, map.last().map_or(State::Good, |part| part.state));
        }
        at = safe;
        if dead {
            let end = (at + jump).min(to);
            add(&mut map, at, end, State::Dead);
            progress(at, Duration::ZERO, State::Dead);
            (at, jump) = (end, (jump * 2).min(MAX_JUMP));
        } else {
            jump = FIRST_JUMP;
        }
    }
    Ok(map)
}

/// Goes back from the end of every dead part until the first bad scout, so less space is lost.
pub fn trim(disk: &mut impl Device, map: Vec<Part>) -> Result<Vec<Part>, Lost> {
    let mut result = Vec::new();
    for part in map {
        if part.state != State::Dead {
            add(&mut result, part.from, part.to, part.state);
            continue;
        }
        let mut end = part.to;
        while end > part.from {
            let at = end.saturating_sub(MB).max(part.from);
            if at_sector(at, disk.read(at, TINY.min(end - at)))? >= SLOW {
                break;
            }
            end = at;
        }
        if end > part.from {
            add(&mut result, part.from, end, State::Dead);
        }
        for at in (end..part.to).step_by(CHUNK as usize) {
            write_part(disk, &mut result, at, (at + CHUNK).min(part.to))?;
        }
    }
    Ok(result)
}

/// Reads everything that is not dead. A weak place is written once more; when it stays weak it is returned.
pub fn check(disk: &mut impl Device, map: &[Part], mut progress: impl FnMut(u64)) -> Result<Vec<u64>, Lost> {
    let mut weak = Vec::new();
    for part in map.iter().filter(|part| part.state != State::Dead) {
        for at in (part.from..part.to).step_by(MB as usize) {
            let size = MB.min(part.to - at);
            progress(at);
            if at_sector(at, disk.read(at, size))? < SLOW {
                continue;
            }
            at_sector(at, disk.rewrite(at, size))?;
            if at_sector(at, disk.read(at, size))? >= SLOW {
                weak.push(at);
            }
        }
    }
    Ok(weak)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Every write heals weak sectors. A sector in the dead zone needs 3 seconds, always.
    #[derive(Default)]
    struct Fake {
        weak: HashSet<u64>,
        dead: std::ops::Range<u64>,
        refuses: Option<u64>,
        gone_at: Option<u64>,
        written: Vec<(u64, u64)>,
        time: Duration,
    }

    impl Fake {
        fn answer(&mut self, sector: u64, count: u64, base: u64, weak_costs: bool) -> Result<Duration, String> {
            if self.gone_at.is_some_and(|gone| sector + count > gone) {
                return Err("gone".into());
            }
            let inside = self.dead.end.min(sector + count).saturating_sub(self.dead.start.max(sector)).div_ceil(8);
            let weak = if weak_costs { self.weak.iter().filter(|&&s| s >= sector && s < sector + count).count() as u64 } else { 0 };
            let time = Duration::from_millis(base + count / MB * 10 + (inside + weak) * 3000);
            self.time += time;
            Ok(time)
        }
    }

    impl Device for Fake {
        fn rewrite(&mut self, sector: u64, count: u64) -> Result<Duration, String> {
            self.written.push((sector, count));
            let time = self.answer(sector, count, 900, false)?;
            if self.refuses.is_some_and(|s| s >= sector && s < sector + count) {
                return Ok(REFUSED);
            }
            self.weak.retain(|&s| s < sector || s >= sector + count);
            Ok(time)
        }
        fn read(&mut self, sector: u64, count: u64) -> Result<Duration, String> {
            self.answer(sector, count, 8, true)
        }
    }

    fn covers(map: &[Part], from: u64, to: u64) -> bool {
        map.first().is_some_and(|p| p.from == from)
            && map.last().is_some_and(|p| p.to == to)
            && map.windows(2).all(|w| w[0].to == w[1].from)
    }

    fn run(disk: &mut Fake, from: u64, to: u64) -> (Vec<Part>, Vec<u64>) {
        let map = write_pass(disk, from, to, |_, _, _| ()).unwrap();
        let map = trim(disk, map).unwrap();
        assert!(covers(&map, from, to), "{map:?}");
        assert!(disk.written.iter().all(|&(s, n)| s >= from && s + n <= to && n > 0), "wrote outside");
        let weak = check(disk, &map, |_| ()).unwrap();
        (map, weak)
    }

    #[test]
    fn weak_sectors_are_healed_by_one_write() {
        let mut disk =
            Fake { weak: (0..100).map(|i| 5000 * MB + i * 8 * MB + if i % 9 == 0 { 0 } else { 24 }).collect(), ..Fake::default() };
        let (map, weak) = run(&mut disk, 5000 * MB, 6000 * MB);
        assert!(disk.weak.is_empty() && weak.is_empty());
        assert!(map.iter().all(|part| part.state != State::Dead));
        assert!(disk.time < Duration::from_secs(120), "{:?}", disk.time);
    }

    #[test]
    fn a_dead_zone_is_left_out_and_only_little_is_lost() {
        let dead = 2000 * MB - 100..5000 * MB;
        let mut disk = Fake { dead: dead.clone(), ..Fake::default() };
        let (map, weak) = run(&mut disk, 1000 * MB, 9000 * MB);
        assert_eq!(weak, [1999 * MB], "only the MB at the edge, which is partly dead");
        let lost: Vec<_> = map.iter().filter(|p| p.state == State::Dead).collect();
        assert_eq!(lost.len(), 1);
        assert!(lost[0].from + 2 * MB > dead.start && lost[0].from < dead.start + 2 * MB, "{lost:?}");
        assert!(lost[0].to >= dead.end && lost[0].to < dead.end + 2 * MB, "{lost:?}");
        assert!(disk.time < Duration::from_secs(900), "3 GB of dead sectors must not cost hours: {:?}", disk.time);
    }

    #[test]
    fn a_dead_place_at_the_end_does_not_stop_the_work() {
        for start in [990 * MB, 998 * MB, 999 * MB + 8] {
            let mut disk = Fake { dead: start..1000 * MB + 24, ..Fake::default() };
            let map = write_pass(&mut disk, 500 * MB, 1000 * MB + 24, |_, _, _| ()).unwrap();
            assert!(covers(&map, 500 * MB, 1000 * MB + 24));
        }
    }

    #[test]
    fn a_refused_write_costs_one_mb_and_not_the_whole_chunk() {
        let mut disk = Fake { refuses: Some(700 * MB + 5), ..Fake::default() };
        let (map, weak) = run(&mut disk, 600 * MB, 900 * MB);
        assert!(weak.is_empty());
        let lost: u64 = map.iter().filter(|p| p.state == State::Dead).map(|p| p.to - p.from).sum();
        assert_eq!(lost, MB);
    }

    #[test]
    fn a_lost_disk_tells_where_to_go_on() {
        let mut disk = Fake { gone_at: Some(700 * MB), ..Fake::default() };
        let lost = write_pass(&mut disk, 600 * MB, 800 * MB, |_, _, _| ()).unwrap_err();
        assert!(lost.sector >= 600 * MB && lost.sector <= 700 * MB);
    }
}
