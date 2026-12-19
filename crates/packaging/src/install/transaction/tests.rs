use super::*;
use Installation::Managed;
use rustix::process::getuid;

fn fixture() -> (tempfile::TempDir, u32) {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("bin")).unwrap();
    fs::create_dir(temp.path().join("lib")).unwrap();
    fs::create_dir_all(temp.path().join("include/app")).unwrap();
    fs::write(temp.path().join("old"), "previous build").unwrap();
    fs::write(temp.path().join("new"), "updated build").unwrap();
    (temp, getuid().as_raw())
}

#[test]
#[cfg_attr(miri, ignore = "requires Linux file locks")]
fn distributed_prefix_waiter_relocks_the_current_file_after_unlink() {
    let (temp, _) = fixture();
    let root = || File::open(temp.path()).unwrap();
    let name = temp.path().join(PREFIX_LOCK);
    let first = std::cell::RefCell::new(Some(lock_distributed(root(), &|| false).unwrap()));
    let polls = std::cell::Cell::new(0);
    let second = lock_distributed(root(), &|| {
        // Release the first installer once the waiter has opened the old inode.
        if polls.replace(polls.get() + 1) == 1 {
            drop(first.take());
            assert!(!name.exists());
        }
        false
    })
    .unwrap();
    assert!(first.borrow().is_none());
    assert!(name.is_file());
    drop(second);
    assert!(!name.exists());

    // Close the descriptors without running the guard's unlink, as on SIGKILL.
    let mut interrupted = lock_distributed(root(), &|| false).unwrap();
    drop(interrupted.sidecar.take());
    drop(interrupted);
    assert!(name.is_file());
    drop(lock_distributed(root(), &|| false).unwrap());
    assert!(!name.exists());

    fs::write(&name, "preexisting").unwrap();
    drop(lock_distributed(root(), &|| false).unwrap());
    assert_eq!(fs::read_to_string(&name).unwrap(), "preexisting");
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn collisions_require_ownership_and_override_for_every_artifact() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    for installed in [
        "bin/app",
        "lib/libapp.so",
        "lib/libapp.a",
        "include/app/app.hpp",
    ] {
        let path = prefix.join(installed);
        fs::copy(prefix.join("old"), &path).unwrap();
        let source = prefix.join("new");
        let files = [
            (Path::new("bin/another"), Payload::File(&source)),
            (Path::new(installed), Payload::File(&source)),
        ];

        let protected = install_into(
            None,
            prefix,
            Managed(prefix),
            files,
            owner ^ 1,
            true,
            &|| false,
        )
        .unwrap_err();
        assert_eq!(protected.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            protected
                .to_string()
                .contains("not owned by the invoking user")
        );
        assert!(!prefix.join("bin/another").exists());

        let existing = install_into(None, prefix, Managed(prefix), files, owner, false, &|| {
            false
        })
        .unwrap_err();
        assert_eq!(existing.kind(), io::ErrorKind::AlreadyExists);
        assert!(existing.to_string().contains("pass --override"));
        assert!(!prefix.join("bin/another").exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), "previous build");

        install_into(None, prefix, Managed(prefix), files, owner, true, &|| false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "updated build");
        assert_eq!(
            fs::read_to_string(prefix.join("bin/another")).unwrap(),
            "updated build"
        );
        assert!(!prefix.join(JOURNAL).exists());
        assert_eq!(
            fs::read_dir(path.parent().unwrap()).unwrap().count(),
            if installed.starts_with("bin/") { 2 } else { 1 }
        );
        fs::remove_file(path).unwrap();
        fs::remove_file(prefix.join("bin/another")).unwrap();
    }
}

fn upgrade(prefix: &Path, owner: u32, interrupt: impl Fn() -> bool) -> io::Result<PathBuf> {
    let original = prefix.join("lib/libapp.so");
    fs::copy(prefix.join("old"), &original).unwrap();
    fs::set_permissions(&original, fs::Permissions::from_mode(0o640)).unwrap();
    let source = prefix.join("new");
    let files = [
        (Path::new("lib/libapp.so"), Payload::File(&source)),
        (Path::new("bin/added"), Payload::File(&source)),
    ];
    install_into(
        None,
        prefix,
        Managed(prefix),
        files,
        owner,
        true,
        &interrupt,
    )
}

fn assert_rolled_back(prefix: &Path) {
    let original = prefix.join("lib/libapp.so");
    assert_eq!(fs::read_to_string(&original).unwrap(), "previous build");
    assert_eq!(
        fs::metadata(&original).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(!prefix.join("bin/added").exists());
    assert!(!prefix.join(JOURNAL).exists());
    assert_eq!(fs::read_dir(prefix.join("lib")).unwrap().count(), 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn interruption_removes_new_files_and_restores_replaced_files() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    let error = upgrade(prefix, owner, || prefix.join("bin/added").is_file()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_rolled_back(prefix);
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn upgrade_preserves_in_place_edits_made_after_staging() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    let library = prefix.join("lib/libapp.so");
    let edited = std::cell::Cell::new(false);
    let error = upgrade(prefix, owner, || {
        if prefix.join(JOURNAL).join("ready").exists() && !edited.replace(true) {
            fs::write(&library, "concurrent edit").unwrap();
        }
        false
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("changed during installation"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(library).unwrap(), "concurrent edit");
    assert!(!prefix.join("bin/added").exists());
    assert!(!prefix.join(JOURNAL).exists());
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn interrupted_upgrade_keeps_both_a_post_publication_edit_and_the_backup() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    let library = prefix.join("lib/libapp.so");
    let error = upgrade(prefix, owner, || {
        if prefix.join("bin/added").exists() {
            fs::write(&library, "user edit").unwrap();
            return true;
        }
        false
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("changed after publication"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&library).unwrap(), "user edit");
    let backup = fs::read_dir(prefix.join("lib"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "backup"))
        .unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), "previous build");
    assert!(!prefix.join("bin/added").exists());
    // Resolve the conflict and retry the interrupted cleanup.
    fs::rename(backup, library).unwrap();
    recover_pending(None, prefix).unwrap();
    assert_rolled_back(prefix);
}

fn interrupt_upgrade(prefix: &Path, owner: u32) {
    let added = prefix.join("bin/added");
    let result = std::panic::catch_unwind(|| {
        upgrade(prefix, owner, || {
            assert!(!added.is_file(), "simulated process loss");
            false
        })
        .unwrap();
    });
    assert!(result.is_err());
    assert!(prefix.join(JOURNAL).is_dir());
    assert_eq!(
        fs::read_to_string(prefix.join("lib/libapp.so")).unwrap(),
        "updated build"
    );
    assert!(added.is_file());
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn recovery_accepts_a_new_device_number_only_for_the_same_filesystem() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    interrupt_upgrade(prefix, owner);
    let journal = prefix.join(JOURNAL);
    let mut mount = Mount::read(&File::open(prefix).unwrap()).unwrap();
    mount.device ^= 1;
    let ready = journal.join("ready");
    let mut entries: Vec<Identity> = serde_json::from_slice(&fs::read(&ready).unwrap()).unwrap();
    for entry in &mut entries {
        entry.device = mount.device;
    }
    fs::write(ready, serde_json::to_vec(&entries).unwrap()).unwrap();
    let save_mount = |value: &Mount| {
        fs::write(journal.join("mount"), serde_json::to_vec(value).unwrap()).unwrap();
    };
    mount.fsid ^= 1;
    save_mount(&mount);
    let error = recover_pending(None, prefix).unwrap_err();
    assert!(error.to_string().contains("filesystem mismatch"));
    assert!(prefix.join("bin/added").is_file());
    mount.fsid ^= 1;
    save_mount(&mount);
    recover_pending(None, prefix).unwrap();
    assert_rolled_back(prefix);
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn next_install_recovers_a_partially_published_transaction() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    interrupt_upgrade(prefix, owner);

    // Simulate recovery after upgrading from the device/inode-only journal.
    let ready = prefix.join(JOURNAL).join("ready");
    let mut entries: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(&ready).unwrap()).unwrap();
    for entry in &mut entries {
        entry.as_object_mut().unwrap().remove("version");
    }
    fs::write(ready, serde_json::to_vec(&entries).unwrap()).unwrap();
    recover_pending(None, prefix).unwrap();
    assert_rolled_back(prefix);
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn overriding_a_library_symlink_keeps_its_target_intact() {
    use std::os::unix::fs::symlink;

    let (temp, owner) = fixture();
    let prefix = temp.path();
    let path = Path::new("lib/libapp.so");
    symlink("../old", prefix.join(path)).unwrap();
    let source = prefix.join("new");
    let files = [(path, Payload::File(&source))];
    let interrupted = || fs::symlink_metadata(prefix.join(path)).unwrap().is_file();
    let error = install_into(
        None,
        prefix,
        Managed(prefix),
        files,
        owner,
        true,
        &interrupted,
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(
        fs::read_link(prefix.join(path)).unwrap(),
        Path::new("../old")
    );

    install_into(None, prefix, Managed(prefix), files, owner, true, &|| false).unwrap();
    assert_eq!(
        fs::read_to_string(prefix.join(path)).unwrap(),
        "updated build"
    );
    assert_eq!(
        fs::read_to_string(prefix.join("old")).unwrap(),
        "previous build"
    );
    assert!(!prefix.join(JOURNAL).exists());
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn upgrade_removes_only_obsolete_unmodified_files_from_the_same_checkout() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    let project = prefix.join("checkout");
    let other = prefix.join("other");
    let source = prefix.join("new");
    let files = |paths: &[&'static str]| {
        paths
            .iter()
            .copied()
            .map(|path| (Path::new(path), Payload::File(&source)))
            .collect::<Vec<_>>()
    };
    for (checkout, paths) in [
        (&project, &["bin/old-name", "share/edited"][..]),
        (&project, &["lib/libadded.a"][..]),
        (&other, &["bin/other"][..]),
    ] {
        install_into(
            None,
            prefix,
            Managed(checkout),
            files(paths),
            owner,
            false,
            &|| false,
        )
        .unwrap();
    }
    assert!(prefix.join("bin/old-name").exists());
    fs::write(prefix.join("share/edited"), "local changes").unwrap();

    install_into(
        None,
        prefix,
        Managed(&project),
        files(&["bin/new-name"]),
        owner,
        true,
        &|| false,
    )
    .unwrap();
    assert!(!prefix.join("bin/old-name").exists());
    assert!(!prefix.join("lib/libadded.a").exists());
    assert!(prefix.join("bin/new-name").exists());
    assert!(prefix.join("bin/other").exists());
    assert_eq!(
        fs::read_to_string(prefix.join("share/edited")).unwrap(),
        "local changes"
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn uninstall_keeps_modified_transferred_and_untracked_files() {
    use std::os::unix::fs::symlink;

    let (temp, owner) = fixture();
    let prefix = temp.path();
    let checkout = prefix.join("checkout");
    let other = prefix.join("other");
    let source = prefix.join("new");
    let transfer = (Path::new("bin/transfer"), Payload::File(&source));
    let files = [
        transfer,
        (Path::new("bin/remove"), Payload::File(&source)),
        (Path::new("lib/libmodified.a"), Payload::File(&source)),
        (Path::new("share/sub/data"), Payload::File(&source)),
        (Path::new("launch.sh"), Payload::Launcher),
    ];
    install_into(
        None,
        prefix,
        Managed(&checkout),
        files,
        owner,
        false,
        &|| false,
    )
    .unwrap();
    install_into(
        None,
        prefix,
        Managed(&other),
        [transfer],
        owner,
        true,
        &|| false,
    )
    .unwrap();
    fs::write(prefix.join("bin/manual"), "manual install").unwrap();
    fs::set_permissions(
        prefix.join("lib/libmodified.a"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    fs::rename(prefix.join("share/sub"), prefix.join("moved")).unwrap();
    symlink(prefix.join("moved"), prefix.join("share/sub")).unwrap();

    let result = uninstall_from(None, prefix, &checkout, owner, &|| false)
        .unwrap()
        .unwrap();
    assert_eq!((result.removed, result.preserved), (1, 2));
    assert!(!prefix.join("bin/remove").exists());
    for path in [
        "bin/transfer",
        "bin/manual",
        "lib/libmodified.a",
        "moved/data",
        "launch.sh",
    ] {
        assert!(prefix.join(path).exists(), "{path}");
    }
    assert!(
        uninstall_from(None, prefix, &checkout, owner, &|| false)
            .unwrap()
            .is_none()
    );
    let result = uninstall_from(None, prefix, &other, owner, &|| false)
        .unwrap()
        .unwrap();
    assert_eq!(result.removed, 1);
    assert!(!prefix.join("bin/transfer").exists());
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn crash_before_uninstall_commit_restores_files_and_the_manifest() {
    let (temp, owner) = fixture();
    let prefix = temp.path();
    let source = prefix.join("new");
    let path = Path::new("bin/app");
    let second = Path::new("bin/second");
    install_into(
        None,
        prefix,
        Managed(prefix),
        [
            (path, Payload::File(&source)),
            (second, Payload::File(&source)),
        ],
        owner,
        false,
        &|| false,
    )
    .unwrap();
    let manifest = prefix.join(manifest::NAME);
    let original = fs::read(&manifest).unwrap();
    let crashed = std::panic::catch_unwind(|| {
        uninstall_from(None, prefix, prefix, owner, &|| {
            assert_eq!(
                fs::read(&manifest).unwrap(),
                original,
                "simulated process loss"
            );
            false
        })
        .unwrap();
    });
    assert!(crashed.is_err());
    assert!(!prefix.join(path).exists());
    assert!(!prefix.join(second).exists());
    assert_ne!(fs::read(&manifest).unwrap(), original);

    // A competing file is never overwritten. Simulate an interrupted
    // link/unlink restore by giving the backup its original name as well.
    let journal = File::open(prefix.join(JOURNAL)).unwrap();
    let (_, backup) = staging_names(fstat(journal).unwrap().st_ino, 0);
    let backup = prefix.join("bin").join(backup);
    fs::write(prefix.join(path), "unrelated").unwrap();
    assert!(recover_pending(None, prefix).is_err());
    assert_eq!(fs::read_to_string(prefix.join(path)).unwrap(), "unrelated");
    assert!(backup.exists());
    fs::remove_file(prefix.join(path)).unwrap();
    fs::hard_link(&backup, prefix.join(path)).unwrap();
    recover_pending(None, prefix).unwrap();
    assert!(!backup.exists());
    assert_eq!(fs::read(&manifest).unwrap(), original);
    assert_eq!(
        fs::read(prefix.join(path)).unwrap(),
        fs::read(source).unwrap()
    );
    assert!(!prefix.join(JOURNAL).exists());
    let result = uninstall_from(None, prefix, prefix, owner, &|| false)
        .unwrap()
        .unwrap();
    assert_eq!(result.removed, 2);
    assert!(!prefix.join(second).exists());
    assert!(!prefix.join(path).exists());
}
