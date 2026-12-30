//! Runs the real programs on a folder and on a file that is not exFAT.
use std::process::Command;

#[test]
fn disk_test_finds_a_good_folder_good_and_cleans_up() {
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("disk-test-folder");
    let _ = std::fs::remove_dir_all(&folder);
    let run = || Command::new(env!("CARGO_BIN_EXE_disk-test")).arg(&folder).arg("0.03").output().unwrap();
    let output = run();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && text.contains("DONE: every place is good"), "{text}");
    assert!(!folder.exists());
    std::fs::create_dir(&folder).unwrap();
    assert_eq!(run().status.code(), Some(1), "an existing folder can hold files of the user");
}

#[test]
fn exfat_mark_refuses_other_files() {
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("not-exfat.img");
    std::fs::write(&file, vec![1u8; 1 << 20]).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_exfat-mark")).arg(&file).args(["--write", "0-1"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(std::fs::read(&file).unwrap(), vec![1u8; 1 << 20]);
}
