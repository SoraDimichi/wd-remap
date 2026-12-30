# wd-remap

Tools to keep using a hard disk that has damaged areas. They test every place of a drive, and hide the bad places in exFAT.

> **Warning:** a damaged disk can get worse at any time. Use it only for files that you can download again.

```sh
disk-test F:\test                                   # fill the free space, read it back, compare
sudo exfat-mark /dev/sdb1 5000-5200                 # show which blocks it would mark as bad
sudo exfat-mark /dev/sdb1 --write 5000-5200         # mark MB 5000 to 5200 of the partition as bad
```

## Installation

Download the programs for Linux or Windows from [Releases](https://github.com/SoraDimichi/wd-remap/releases).

Or build them from source with [Rust](https://rustup.rs):

```sh
cargo install --git https://github.com/SoraDimichi/wd-remap
```

## The programs

### disk-test

Fills the free space of a drive with data that depends on the position, reads everything back, and compares. It works on Windows and Linux, with every file system, and does not touch existing files.

A place is bad when the disk cannot write it, cannot read it, gives back wrong data, or needs more than 2 seconds two times. Good test files are deleted at the end. **A test file with a bad place stays on the drive**, so nothing else is stored there. Add a number to write less: `disk-test F:\test 3` writes 3 GB.

### exfat-mark

Marks a part of an exFAT partition as bad, in the FAT and in the allocation bitmap. It never touches blocks that hold files. Without `--write` it only shows what it would do. Unmount the partition first.

We filled a marked image completely with the Linux exFAT driver: the marked part did not change. **Windows is not tested.** A new format deletes the marks.

### wd-remap (experiment)

Writes zeros over a damaged area in big blocks, so that the disk replaces its bad sectors. **It did not repair our disk, and it used up spare sectors.** It is here for people who want to continue the work.

It runs only on Windows, only on one model (WD My Passport 0832, 500 GB), and only when the first MB of the disk is empty. It stops after 100 used spare sectors. The last two checks are newer than our tests on the real disk.

## What we learned

One old WD My Passport had two faults:

1. **It blocked itself.** About 35 seconds after power-on, every read became 50 times slower. This is the known WD "slow responding" fault. [OpenSuperClone](https://github.com/ISpillMyDrink/OpenSuperClone) switched off the background scan in the firmware, and the disk was fast again.
2. **The first 140 GB have scratches.** The disk needs about 3 seconds and one spare sector for each bad sector, so no remap program can repair a big area.

The solution was a partition behind the damage. `disk-test` then wrote and read 335 GB without an error.

- Do not send commands with short time limits to such a disk. A USB reset during a slow sector blocks it until you pull the plug.
- A place can be good for reading and bad for writing. Test both.

## Other open source programs

| Program | What it does | Used here |
|---|---|---|
| [OpenSuperClone](https://github.com/ISpillMyDrink/OpenSuperClone) | copies damaged disks, talks to the WD firmware | repaired the firmware fault of our disk |
| [flakyflash](https://github.com/whitslack/flakyflash) | finds and marks bad blocks in FAT and exFAT | the method of `exfat-mark` |
| [F3](https://github.com/AltraMayor/f3) | tests the real size of flash drives | the idea of `disk-test` |
| [BadSectorPartitioner](https://github.com/DIMMSrus/BadSectorPartitioner) | makes partitions around bad areas, with a window | an alternative, we did not run it |

## License

[MIT](LICENSE)
