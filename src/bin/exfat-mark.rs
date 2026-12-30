//! Marks parts of an exFAT file system as bad, so that no system stores anything there.
//! Same method as flakyflash (https://github.com/whitslack/flakyflash): the value FFFFFFF7 in the FAT and a set bit in the allocation bitmap.
//! Usage: exfat-mark <partition or image> [--write] <from>-<to> ...   (MB of 1048576 bytes, counted from the start of the partition)
//! Without --write it only shows what it would do.
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::process::exit;

const BAD: u32 = 0xFFFF_FFF7;
const DIRTY: u8 = 2;
const MB: u64 = 1 << 20;

#[derive(Debug, PartialEq, Default)]
struct Report {
    marked: u32,
    already_bad: u32,
    in_use: u32,
    cluster_bytes: u64,
}

fn read<D: Read + Seek>(disk: &mut D, at: u64, size: usize) -> Result<Vec<u8>, String> {
    let mut data = vec![0; size];
    disk.seek(SeekFrom::Start(at)).and_then(|_| disk.read_exact(&mut data)).map_err(|e| format!("cannot read at {at}: {e}"))?;
    Ok(data)
}

fn write<D: Write + Seek>(disk: &mut D, at: u64, data: &[u8]) -> Result<(), String> {
    disk.seek(SeekFrom::Start(at))
        .and_then(|_| disk.write_all(data))
        .and_then(|()| disk.flush())
        .map_err(|e| format!("cannot write at {at}: {e}"))
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// All clusters of a chain in the FAT.
fn chain(fat: &[u8], first: u32, count: u32) -> Result<Vec<u32>, String> {
    let mut list = vec![first];
    loop {
        let last = list[list.len() - 1];
        if last < 2 || last > count + 1 || list.len() > count as usize {
            return Err("the file system is damaged: broken chain".into());
        }
        let next = u32_at(fat, last as usize * 4);
        if next >= BAD {
            return Ok(list);
        }
        list.push(next);
    }
}

/// Marks every cluster that touches one of the parts (bytes from the start of the file system). Used clusters stay as they are.
fn mark<D: Read + Write + Seek>(
    disk: &mut D,
    parts: &[(u64, u64)],
    really: bool,
    sync: impl Fn(&mut D) -> Result<(), String>,
) -> Result<Report, String> {
    let mut boot = read(disk, 0, 4096)?;
    if &boot[3..11] != b"EXFAT   " || boot[510..512] != [0x55, 0xAA] {
        return Err("there is no exFAT file system here".into());
    }
    let sector = 1u64 << boot[108];
    let cluster = sector << boot[109];
    let (fat_at, fat_size) = (u64::from(u32_at(&boot, 80)) * sector, u64::from(u32_at(&boot, 84)) * sector);
    let (heap, count, root) = (u64::from(u32_at(&boot, 88)) * sector, u32_at(&boot, 92), u32_at(&boot, 96));
    if boot[110] != 1 || fat_size < (u64::from(count) + 2) * 4 {
        return Err("this kind of exFAT is not supported".into());
    }
    let place = |c: u32| heap + u64::from(c - 2) * cluster;

    let mut fat = read(disk, fat_at, fat_size as usize)?;
    let mut entry = None;
    for c in chain(&fat, root, count)? {
        let data = read(disk, place(c), cluster as usize)?;
        entry = entry.or(data.chunks(32).find(|row| row[0] == 0x81).map(|row| (u32_at(row, 20), u32_at(row, 24))));
    }
    let (map_first, map_size) = entry.ok_or("the file system has no block map")?;
    let map_chain = chain(&fat, map_first, count)?;
    let mut map = Vec::new();
    for &c in &map_chain {
        map.extend(read(disk, place(c), cluster as usize)?);
    }
    if (map_size as usize) < (count as usize).div_ceil(8) || map.len() < map_size as usize {
        return Err("the block map has a wrong size".into());
    }

    let mut report = Report { cluster_bytes: cluster, ..Report::default() };
    let mut changed = Vec::new();
    for &(from, to) in parts {
        if from < heap || to <= from || to > place(count + 2) {
            return Err(format!(
                "{} to {} MB is not inside of the data area ({} to {} MB)",
                from / MB,
                to / MB,
                heap.div_ceil(MB),
                place(count + 2) / MB
            ));
        }
        for c in ((from - heap) / cluster) as u32 + 2..((to - heap).div_ceil(cluster)) as u32 + 2 {
            let (byte, bit) = ((c - 2) as usize / 8, 1u8 << ((c - 2) % 8));
            let used = map[byte] & bit != 0;
            match (used, u32_at(&fat, c as usize * 4)) {
                (true, BAD) => report.already_bad += 1,
                (true, _) => report.in_use += 1,
                (false, _) => {
                    map[byte] |= bit;
                    fat[c as usize * 4..][..4].copy_from_slice(&BAD.to_le_bytes());
                    changed.push(c);
                    report.marked += 1;
                }
            }
        }
    }
    if !really || changed.is_empty() {
        return Ok(report);
    }

    let flags = boot[106];
    boot[106] = flags | DIRTY;
    write(disk, 0, &boot)?;
    sync(disk)?;
    let mut pages: Vec<usize> = changed.iter().map(|&c| c as usize * 4 / 4096).collect();
    pages.dedup();
    for page in pages {
        let end = ((page + 1) * 4096).min(fat.len());
        write(disk, fat_at + page as u64 * 4096, &fat[page * 4096..end])?;
    }
    for (i, &c) in map_chain.iter().enumerate() {
        write(disk, place(c), &map[i * cluster as usize..][..cluster as usize])?;
    }
    sync(disk)?;
    let used: u64 = map[..(count as usize).div_ceil(8)].iter().map(|b| u64::from(b.count_ones())).sum();
    boot[106] = flags;
    boot[112] = (used * 100 / u64::from(count)) as u8;
    write(disk, 0, &boot)?;
    sync(disk)?;
    Ok(report)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let really = args.iter().any(|a| a == "--write");
    let rest: Vec<&String> = args.iter().filter(|a| *a != "--write").collect();
    let parts: Option<Vec<(u64, u64)>> = rest
        .iter()
        .skip(1)
        .map(|a| a.split_once('-').and_then(|(a, b)| Some((a.parse::<u64>().ok()? * MB, b.parse::<u64>().ok()? * MB))))
        .collect();
    let (Some(path), Some(parts)) = (rest.first(), parts.filter(|p| !p.is_empty())) else {
        eprintln!("usage: exfat-mark <partition or image> [--write] <from MB>-<to MB> ...");
        exit(2);
    };
    let mut options = OpenOptions::new();
    options.read(true).write(really);
    #[cfg(target_os = "linux")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_EXCL); // Linux refuses a mounted partition
    let result = options
        .open(path)
        .map_err(|e| format!("cannot open {path}: {e}"))
        .and_then(|mut disk| mark(&mut disk, &parts, really, |d: &mut File| d.sync_all().map_err(|e| e.to_string())));
    match result {
        Ok(r) => println!(
            "{}: {} blocks of {} KB ({} MB), already bad: {}, in use and not touched: {}",
            if really { "marked as bad" } else { "DRY RUN, would mark" },
            r.marked,
            r.cluster_bytes / 1024,
            u64::from(r.marked) * r.cluster_bytes / MB,
            r.already_bad,
            r.in_use
        ),
        Err(text) => {
            eprintln!("STOP: {text}");
            exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const HEAP: u64 = 8192;

    /// 64 clusters of 4 KB: 2 = block map, 3 = root directory, 4 = a file
    fn small() -> Cursor<Vec<u8>> {
        let mut d = vec![0u8; (HEAP + 64 * 4096) as usize];
        d[3..11].copy_from_slice(b"EXFAT   ");
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        [(80, 8u32), (84, 1), (88, 16), (92, 64), (96, 3)].iter().for_each(|&(at, v)| d[at..at + 4].copy_from_slice(&v.to_le_bytes()));
        (d[108], d[109], d[110]) = (9, 3, 1);
        [2, 3, 4].iter().for_each(|c| d[4096 + c * 4..][..4].copy_from_slice(&u32::MAX.to_le_bytes()));
        d[HEAP as usize] = 0b111;
        let row = HEAP as usize + 4096;
        d[row] = 0x81;
        d[row + 20..row + 24].copy_from_slice(&2u32.to_le_bytes());
        d[row + 24..row + 32].copy_from_slice(&8u64.to_le_bytes());
        Cursor::new(d)
    }

    fn at(c: u64) -> u64 {
        HEAP + (c - 2) * 4096
    }

    #[test]
    fn marks_both_places_and_leaves_files_alone() {
        let mut d = small();
        let report = mark(&mut d, &[(at(4), at(7) + 1)], true, |_| Ok(())).unwrap();
        assert_eq!(report, Report { marked: 3, already_bad: 0, in_use: 1, cluster_bytes: 4096 });
        let b = d.into_inner();
        assert_eq!([4, 5, 6, 7, 8].map(|c| u32_at(&b, 4096 + c * 4)), [u32::MAX, BAD, BAD, BAD, 0]);
        assert_eq!(b[HEAP as usize], 0b0011_1111);
        assert_eq!((b[106], b[112]), (0, 9), "not dirty any more, 6 of 64 used");
    }

    #[test]
    fn dry_run_and_repeat_change_nothing() {
        let mut d = small();
        let before = d.get_ref().clone();
        assert_eq!(mark(&mut d, &[(at(10), at(12))], false, |_| Ok(())).unwrap().marked, 2);
        assert_eq!(d.get_ref(), &before);
        mark(&mut d, &[(at(10), at(12))], true, |_| Ok(())).unwrap();
        assert_eq!(mark(&mut d, &[(at(10), at(12))], true, |_| Ok(())).unwrap().already_bad, 2);
    }

    #[test]
    fn refuses_wrong_places_and_wrong_disks() {
        let mut d = small();
        assert!(mark(&mut d, &[(0, 4096)], true, |_| Ok(())).is_err());
        assert!(mark(&mut d, &[(at(60), at(70))], true, |_| Ok(())).is_err());
        assert!(mark(&mut Cursor::new(vec![0u8; 8192]), &[(4096, 8192)], true, |_| Ok(())).is_err());
    }

    #[test]
    fn a_break_in_the_middle_leaves_the_warning_flag() {
        let mut d = small();
        let steps = std::cell::Cell::new(0);
        let result = mark(&mut d, &[(at(10), at(12))], true, |_| {
            steps.set(steps.get() + 1);
            if steps.get() == 2 {
                Err("power lost".into())
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(d.get_ref()[106], DIRTY);
    }
}
