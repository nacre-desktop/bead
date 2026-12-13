// SPDX-License-Identifier: MIT
use std::process::Command;

#[test]
fn errors_print_readable_multiline_text_and_exit_one() {
    let folder = std::env::temp_dir().join(format!("bead-cli-errors-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("bead.toml"), "id = 'x.y'\ntitle = \n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bead"))
        .arg("check")
        .arg(&folder)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("Error: "), "{stderr}");
    assert!(stderr.trim_end().lines().count() > 1, "{stderr}");
    assert!(
        !stderr.contains("\\n") && !stderr.contains("Error: \""),
        "{stderr}"
    );
}

#[test]
fn a_non_utf8_argument_is_an_error_not_a_panic() {
    use std::os::unix::ffi::OsStrExt;
    let word = std::ffi::OsStr::from_bytes(b"\xff");
    for args in [
        vec![word],
        vec!["check".as_ref(), word],
        vec!["check".as_ref(), ".".as_ref(), word],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_bead"))
            .args(&args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        // B0539: 101 is a panic; a bad word exits 1 or 2 with a message.
        assert!(
            matches!(out.status.code(), Some(1 | 2)),
            "{args:?}: {stderr}"
        );
    }
}
