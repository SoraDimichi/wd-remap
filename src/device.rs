//! The real disk: SCSI commands through Windows with their own long time limits, so Windows never resets the disk while it works.
use crate::remap::{Device, REFUSED};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SECTORS: u64 = 976_707_584;
const PIECE: u64 = 1024; // 512 KB for one command
const PATIENCE: u32 = 1800; // seconds, for a command that writes or reads
const MOST_SPARES: u64 = 100; // a damaged area can use up all spare sectors of the disk
const SHORT: u32 = 60; // seconds, for the first questions, when the disk may hang already

#[link(name = "kernel32")]
extern "system" {
    fn DeviceIoControl(
        handle: *mut c_void,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        got: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

#[repr(C)]
struct Packet {
    length: u16,
    status: u8,
    path: u8,
    target: u8,
    lun: u8,
    cdb_length: u8,
    sense_length: u8,
    direction: u8,
    size: u32,
    timeout: u32,
    data: *mut c_void,
    sense_offset: u32,
    cdb: [u8; 16],
    filler: u32,
    sense: [u8; 32],
}

#[repr(C, align(4096))]
struct Buffer([u8; (PIECE * 512) as usize]);

pub struct Passport {
    pub patience: u32,
    first_replaced: Option<u64>,
    over: bool,
    file: File,
    buffer: Box<Buffer>,
}

pub struct Health {
    pub replaced: u64,
    pub waiting: u64,
    pub spare_value: u8,
}

fn ask(file: &File, code: u32, input: &[u8], output: &mut [u8]) -> bool {
    let mut got = 0;
    // SAFETY: both slices live during the call and their sizes are passed with them
    unsafe {
        DeviceIoControl(
            file.as_raw_handle().cast(),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut got,
            std::ptr::null_mut(),
        ) != 0
    }
}

fn open(disk: u32, access: u32) -> Option<File> {
    OpenOptions::new().access_mode(access).share_mode(3).custom_flags(0xA000_0000).open(format!(r"\\.\PhysicalDrive{disk}")).ok()
}

// exact size, name and USB, from the memory of Windows, without asking the disk
fn is_passport(file: &File) -> bool {
    let (mut shape, mut about) = ([0u8; 256], [0u8; 1024]);
    if !ask(file, 0x700A0, &[], &mut shape) || !ask(file, 0x2D1400, &[0; 12], &mut about) {
        return false;
    }
    let size = u64::from_le_bytes(shape[24..32].try_into().unwrap());
    let name = u32::from_le_bytes(about[16..20].try_into().unwrap()) as usize;
    size == SECTORS * 512 && about[28] == 7 && about.get(name..).is_some_and(|text| text.starts_with(b"My Passport"))
}

impl Passport {
    pub fn open() -> Result<Passport, String> {
        let disk =
            (0..32).find(|&disk| open(disk, 0).is_some_and(|file| is_passport(&file))).ok_or("the WD My Passport is not connected")?;
        let file = open(disk, 0xC000_0000).ok_or("cannot open the disk, please start this program as administrator")?;
        if !is_passport(&file) {
            return Err("this is not the WD My Passport".into());
        }
        Ok(Passport { patience: SHORT, first_replaced: None, over: false, file, buffer: Box::new(Buffer([0; (PIECE * 512) as usize])) })
    }

    // direction: 0 = to the disk, 1 = from the disk, 2 = no data
    fn command(&mut self, cdb: &[u8], bytes: usize, direction: u8, timeout: u32) -> Result<Duration, String> {
        let mut packet = Packet {
            length: 56,
            status: 0,
            path: 0,
            target: 0,
            lun: 0,
            cdb_length: cdb.len() as u8,
            sense_length: 32,
            direction,
            size: bytes as u32,
            timeout,
            data: if bytes > 0 { self.buffer.0.as_mut_ptr().cast() } else { std::ptr::null_mut() },
            sense_offset: std::mem::offset_of!(Packet, sense) as u32,
            cdb: [0; 16],
            filler: 0,
            sense: [0; 32],
        };
        packet.cdb[..cdb.len()].copy_from_slice(cdb);
        let (size, mut got, start) = (std::mem::size_of::<Packet>() as u32, 0, Instant::now());
        let pointer: *mut c_void = (&raw mut packet).cast();
        // SAFETY: packet and buffer live during the call, bytes is never more than the size of the buffer
        let ok = unsafe {
            DeviceIoControl(self.file.as_raw_handle().cast(), 0x4D014, pointer, size, pointer, size, &mut got, std::ptr::null_mut()) != 0
        };
        if !ok {
            return Err(std::io::Error::last_os_error().to_string());
        }
        match packet.status {
            0 => Ok(start.elapsed()),
            _ => Err(format!("the disk reports error {:x}/{:02x}/{:02x}", packet.sense[2] & 15, packet.sense[12], packet.sense[13])),
        }
    }

    fn move_data(&mut self, write: bool, sector: u64, count: u64) -> Result<(), String> {
        assert!(sector + count <= SECTORS && (!write || sector >= 2048), "outside of the allowed part of the disk");
        for at in (sector..sector + count).step_by(PIECE as usize) {
            let part = PIECE.min(sector + count - at);
            let (lba, n) = ((at as u32).to_be_bytes(), (part as u16).to_be_bytes());
            let cdb = [if write { 0x2A } else { 0x28 }, 0, lba[0], lba[1], lba[2], lba[3], 0, n[0], n[1], 0];
            if write {
                self.buffer.0.fill(0);
            }
            let time = self.command(&cdb, (part * 512) as usize, u8::from(!write), self.patience)?;
            if write && time.as_secs() >= 1 {
                self.count_spares()?;
            }
        }
        Ok(())
    }

    // stops the program before it uses up the spare sectors of the disk
    fn count_spares(&mut self) -> Result<(), String> {
        let replaced = self.health()?.replaced;
        let first = self.first_replaced.unwrap_or(replaced);
        if replaced >= first + MOST_SPARES {
            self.over = true;
            return Err(format!("this run used {} spare sectors, the area is too damaged to repair", replaced - first));
        }
        Ok(())
    }

    // the USB chip answers its own flush command at once, so the disk behind it is asked directly (ATA FLUSH CACHE)
    fn flush(&mut self) -> Result<Duration, String> {
        self.command(&[0xA1, 0x06, 0, 0, 0, 0, 0, 0, 0xA0, 0xE7, 0, 0], 0, 2, self.patience)
    }

    /// From now on wait up to 30 minutes for one command: a reset in the middle of a repair makes the disk hang.
    pub fn be_patient(&mut self) {
        self.patience = PATIENCE;
    }

    // a bad place is an answer, a lost disk is an error
    fn judge(&mut self, result: Result<Duration, String>) -> Result<Duration, String> {
        let time = match result {
            Err(_) if !self.over && self.comes_back() => REFUSED,
            other => other?,
        };
        if time.as_secs() >= 1 {
            self.settle()?;
        }
        Ok(time)
    }

    // after a slow answer: is only this place bad, or is the whole disk slow now? Good places far away tell it
    pub fn settle(&mut self) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed().as_secs() < 300 {
            let any = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.subsec_micros() as u64);
            let begin = Instant::now();
            if self.move_data(false, 500_000_000 + any % 200_000 * 2048, 8).is_ok() && begin.elapsed().as_millis() < 500 {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err("the whole disk is slow now, also at good places".into())
    }

    // after an error: is the disk only busy? It is gone when Windows does not know it any more
    fn comes_back(&mut self) -> bool {
        let start = Instant::now();
        while start.elapsed().as_secs() < 600 && is_passport(&self.file) {
            if self.health().is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        false
    }

    /// True after "clean" in diskpart, which writes zeros over the first MB. Every partition table or file system leaves something there.
    pub fn is_empty(&mut self) -> Result<bool, String> {
        for at in [0, PIECE] {
            self.move_data(false, at, PIECE)?;
            if self.buffer.0.iter().any(|&byte| byte != 0) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn health(&mut self) -> Result<Health, String> {
        self.command(&[0xA1, 0x08, 0x0E, 0xD0, 1, 0, 0x4F, 0xC2, 0xA0, 0xB0, 0, 0], 512, 1, SHORT)?;
        let value = |id: u8| {
            let row = self.buffer.0[2..362].chunks(12).find(|row| row[0] == id)?;
            Some((row[3], u32::from_le_bytes(row[5..9].try_into().unwrap()) as u64))
        };
        let (spare_value, replaced) = value(5).ok_or("the health record is empty")?;
        self.first_replaced.get_or_insert(replaced);
        Ok(Health { replaced, waiting: value(197).map_or(0, |(_, raw)| raw), spare_value })
    }
}

impl Device for Passport {
    fn rewrite(&mut self, sector: u64, count: u64) -> Result<Duration, String> {
        let start = Instant::now();
        let result = self.move_data(true, sector, count).and_then(|()| self.flush());
        self.judge(result.map(|_| start.elapsed()))
    }

    fn read(&mut self, sector: u64, count: u64) -> Result<Duration, String> {
        let start = Instant::now();
        let result = self.move_data(false, sector, count);
        self.judge(result.map(|()| start.elapsed()))
    }
}
