use pretty_assertions::assert_eq;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;

use super::*;

fn skip_without_elevation() -> bool {
    let elevated = crate::is_elevated().expect("query elevation");
    if !elevated {
        eprintln!("requires an elevated Windows runner");
    }
    !elevated
}

fn levels(base: &Path) -> Vec<PathBuf> {
    levels_below(base, &base.join("daemon").join("state"))
        .expect("levels")
        .expect("path is below the base")
}

fn sddl(path: &Path) -> String {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference = 'Stop'; (Get-Acl -LiteralPath $env:CODEX_TEST_DIRECTORY).Sddl",
        ])
        .env("CODEX_TEST_DIRECTORY", path)
        .output()
        .expect("inspect ACL");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn levels_cover_only_paths_below_the_base() -> io::Result<()> {
    let base = Path::new(r"C:\Base\CodexElevated");
    let expected = Some(vec![
        base.to_path_buf(),
        base.join("daemon"),
        base.join("daemon").join("state"),
    ]);
    for path in [
        r"C:\Base\CodexElevated\daemon\state",
        r"\\?\C:\Base\CodexElevated\daemon\state",
        r"C:\Base\CodexElevated\other\..\daemon\state",
    ] {
        assert_eq!(levels_below(base, Path::new(path))?, expected);
    }
    for path in [
        r"C:\Base\CodexElevatedOther\state",
        r"C:\Base\CodexElevated\..\state",
        r"D:\Base\CodexElevated\state",
    ] {
        assert_eq!(levels_below(base, Path::new(path))?, None);
    }
    Ok(())
}

#[test]
fn every_spelling_of_the_base_gets_the_same_levels() -> io::Result<()> {
    let base = elevated_state_base()?;
    let program_data = base.parent().expect("ProgramData");
    let expected = Some(vec![base.clone(), base.join("daemon")]);
    let mut spellings = vec![
        PathBuf::from(base.to_string_lossy().to_lowercase()),
        PathBuf::from(base.to_string_lossy().to_uppercase()),
        PathBuf::from(format!(r"\\.\{}", base.display())),
    ];
    let long: Vec<u16> = program_data
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut short = [0u16; 260];
    // SAFETY: the input is NUL-terminated and the length matches the live output buffer.
    let length = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
            long.as_ptr(),
            short.as_mut_ptr(),
            short.len() as u32,
        )
    } as usize;
    // Volumes without short names return the long one, which must match as well.
    assert!(length > 0 && length < short.len());
    spellings
        .push(PathBuf::from(OsString::from_wide(&short[..length])).join(ELEVATED_STATE_DIR_NAME));
    for spelling in spellings {
        let path = spelling.join("daemon");
        assert_eq!(levels_below(&base, &path)?, expected, "{}", path.display());
        assert!(is_elevated_state_path(&path)?, "{}", path.display());
    }
    assert!(!is_elevated_state_path(&program_data.join("daemon"))?);
    Ok(())
}

#[test]
fn elevated_process_refuses_user_only_directories_outside_the_base() {
    if skip_without_elevation() {
        return;
    }
    let temp = tempfile::TempDir::new().expect("temp directory");
    let user_only = temp.path().join("user");
    create_private_directory(&user_only, DirectoryAccess::CurrentUser).expect("user directory");
    let before = sddl(&user_only);
    for result in [
        crate::prepare_private_directory(&user_only),
        crate::validate_private_socket_path(&user_only.join("socket")).map(|_| ()),
    ] {
        assert_eq!(
            result.expect_err("user-only directory").kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    assert_eq!(sddl(&user_only), before);

    let admin_only = temp.path().join("admin");
    crate::prepare_private_directory(&admin_only).expect("administrator directory");
    validate_directory(&admin_only, DirectoryAccess::Administrators).expect("admin only");
    crate::validate_private_socket_path(&admin_only.join("socket")).expect("same policy");
}

#[test]
fn elevated_process_refuses_paths_without_a_drive() {
    if skip_without_elevation() {
        return;
    }
    let path = Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\state");
    assert_eq!(
        crate::prepare_private_directory(path)
            .expect_err("no drive")
            .kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn elevated_directories_admit_only_administrators_and_system() {
    if skip_without_elevation() {
        return;
    }
    let temp = tempfile::TempDir::new().expect("temp directory");
    let levels = levels(&temp.path().join("base"));
    let missing = validate_levels(&levels).expect_err("nothing exists yet");
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    assert!(!levels[0].exists());

    // The second call must accept the directories made by the first.
    for _ in 0..2 {
        prepare_levels(&levels).expect("administrator directories");
    }
    for level in &levels {
        let sddl = sddl(level);
        let (owner, dacl) = sddl.split_once("D:").expect("DACL");
        assert!(owner.starts_with("O:BA"), "{sddl}");
        let (flags, entries) = dacl.split_at(dacl.find('(').expect("entries"));
        assert!(flags.contains('P'), "{sddl}");
        // Windows PowerShell may list the entries in another order than Windows stores them.
        let mut entries = entries.split_inclusive(')').collect::<Vec<_>>();
        entries.sort_unstable();
        assert_eq!(entries, ["(A;OICI;FA;;;BA)", "(A;OICI;FA;;;SY)"], "{sddl}");
    }
    let (_path, _guard) = validate_levels(&levels).expect("validated");
    assert!(std::fs::rename(&levels[2], temp.path().join("moved")).is_err());
}

#[test]
fn elevated_directories_refuse_unsafe_existing_levels_without_repair() {
    if skip_without_elevation() {
        return;
    }
    for unsafe_level in 0..3 {
        let temp = tempfile::TempDir::new().expect("temp directory");
        let levels = levels(&temp.path().join("base"));
        prepare_levels(&levels[..unsafe_level]).expect("safe parents");
        if unsafe_level == 0 {
            // The right owner alone is not enough: this one inherits its DACL.
            std::fs::create_dir(&levels[0]).expect("inherited directory");
        } else {
            create_private_directory(&levels[unsafe_level], DirectoryAccess::CurrentUser)
                .expect("user-owned directory");
        }
        let before = sddl(&levels[unsafe_level]);
        for result in [
            prepare_levels(&levels),
            validate_levels(&levels).map(|_| ()),
        ] {
            assert_eq!(
                result.expect_err("unsafe level").kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(sddl(&levels[unsafe_level]), before);
        assert!(
            levels
                .get(unsafe_level + 1)
                .is_none_or(|level| !level.exists())
        );
    }
}

#[test]
fn elevated_directories_refuse_junctions() {
    if skip_without_elevation() {
        return;
    }
    let temp = tempfile::TempDir::new().expect("temp directory");
    // Even a junction to a valid administrator directory must be refused.
    let target = levels(&temp.path().join("target"));
    prepare_levels(&target).expect("target");
    let base = temp.path().join("base");
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:CODEX_TEST_LINK -Target $env:CODEX_TEST_TARGET | Out-Null"])
        .env("CODEX_TEST_LINK", &base)
        .env("CODEX_TEST_TARGET", &target[0])
        .output()
        .expect("create junction");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let levels = levels(&base);
    for result in [
        prepare_levels(&levels),
        validate_levels(&levels).map(|_| ()),
    ] {
        assert_eq!(
            result.expect_err("junction").kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
