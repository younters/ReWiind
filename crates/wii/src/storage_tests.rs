use super::*;

fn attributes(owner: u32) -> Attributes {
    Attributes {
        owner,
        group: owner as u16 + 1,
        owner_access: 3,
        group_access: 2,
        other_access: 1,
        flags: 0xa5,
    }
}

fn create_file(storage: &mut Storage, path: &str) {
    storage.create_file(path, Attributes::default()).unwrap();
}

fn create_directory(storage: &mut Storage, path: &str) {
    storage
        .create_directory(path, Attributes::default())
        .unwrap();
}

fn write_file(storage: &mut Storage, path: &str, contents: &[u8]) {
    let handle = storage.open(path, false, true).unwrap();
    assert_eq!(storage.write(handle, contents), Ok(contents.len() as u32));
    storage.close(handle).unwrap();
}

fn assert_consistent(storage: &Storage) {
    let stats = storage.stats();
    let mut non_root_entries = 0_u32;
    let mut used_clusters = 0_u64;
    for (index, entry) in storage.entries.iter().enumerate() {
        let Some(entry) = entry else { continue };
        if index != 0 {
            non_root_entries += 1;
        }
        if let EntryKind::File(file) = &entry.kind {
            used_clusters += clusters_for_len(file.contents.len());
        }
    }
    assert_eq!(stats.used_inodes, non_root_entries + 1);
    assert_eq!(stats.free_inodes + stats.used_inodes, TOTAL_INODES);
    assert_eq!(stats.used_clusters as u64, used_clusters);
    assert_eq!(
        stats.free_clusters + stats.used_clusters + stats.reserved_clusters,
        TOTAL_CLUSTERS
    );
    assert_eq!(stats.cluster_size, CLUSTER_SIZE);
    assert_eq!(stats.bad_clusters, 0);
    for open in storage.handles.values() {
        let EntryKind::File(file) = &storage.entry(open.entry).kind else {
            panic!("an open handle refers to a directory");
        };
        assert!(open.position as usize <= file.contents.len());
    }
}

#[test]
fn error_codes_display_and_standard_error() {
    fn requires_standard_error<E: std::error::Error>() {}
    requires_standard_error::<StorageError>();

    let errors = [
        (StorageError::Invalid, -101),
        (StorageError::Denied, -102),
        (StorageError::Exists, -105),
        (StorageError::NotFound, -106),
        (StorageError::NoInodes, -107),
        (StorageError::NoClusters, -108),
        (StorageError::TooManyOpen, -109),
        (StorageError::TooDeep, -110),
        (StorageError::InUse, -111),
        (StorageError::Busy, -118),
    ];
    for (error, code) in errors {
        assert_eq!(error.code(), code);
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn rule_1_paths_validate_fully_before_depth_and_lookup() {
    let mut storage = Storage::new();
    let invalid = [
        "",
        "relative",
        "/has space",
        "/line\nfeed",
        "/non-ascii-é",
        "//double",
        "/trailing/",
        "/./dot",
        "/../dotdot",
        "/abcdefghijklm",
    ];
    for path in invalid {
        assert_eq!(
            storage.create_directory(path, Attributes::default()),
            Err(StorageError::Invalid),
            "{path:?}"
        );
    }

    let four_long = "/aaaaaaaaaaaa/bbbbbbbbbbbb/cccccccccccc/dddddddddddd";
    assert_eq!(four_long.len(), 52);
    let path_63 = format!("{four_long}/eeeeeeeeee");
    let path_64 = format!("{four_long}/eeeeeeeeeee");
    assert_eq!(path_63.len(), 63);
    assert_eq!(path_64.len(), 64);
    assert_eq!(storage.attributes(&path_63), Err(StorageError::NotFound));
    assert_eq!(storage.attributes(&path_64), Err(StorageError::Invalid));

    let too_deep = "/a/a/a/a/a/a/a/a/a";
    assert_eq!(
        storage.create_file(too_deep, Attributes::default()),
        Err(StorageError::TooDeep)
    );
    assert_eq!(
        storage.create_file("/a/a/a/a/a/a/a/a//", Attributes::default()),
        Err(StorageError::Invalid)
    );
    assert_eq!(storage.rename("/", too_deep), Err(StorageError::TooDeep));

    create_directory(&mut storage, "/Case");
    create_directory(&mut storage, "/case");
    assert_eq!(
        storage.read_directory("/"),
        Ok(vec!["Case".into(), "case".into()])
    );
    assert!(storage.entries[0].is_some());
}

#[test]
fn rule_2_lookup_distinguishes_missing_paths_and_file_intermediates() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/file");
    assert_eq!(storage.attributes("/missing"), Err(StorageError::NotFound));
    assert_eq!(
        storage.attributes("/missing/child"),
        Err(StorageError::NotFound)
    );
    assert_eq!(
        storage.attributes("/file/child"),
        Err(StorageError::NotFound)
    );
    assert_eq!(
        storage.create_file("/file/child", Attributes::default()),
        Err(StorageError::NotFound)
    );
}

#[test]
fn rule_3_create_checks_parent_existence_then_inode_limit() {
    let mut storage = Storage::new();
    assert_eq!(
        storage.create_directory("/", Attributes::default()),
        Err(StorageError::Exists)
    );
    assert_eq!(
        storage.create_file("/", Attributes::default()),
        Err(StorageError::Exists)
    );
    assert_eq!(
        storage.create_file("/absent/file", Attributes::default()),
        Err(StorageError::NotFound)
    );

    storage.create_directory("/parent", attributes(40)).unwrap();
    storage.create_file("/parent/file", attributes(90)).unwrap();
    storage
        .create_directory("/parent/directory", attributes(90))
        .unwrap();
    assert_eq!(
        storage.attributes("/parent/file"),
        Ok(Attributes {
            owner: 40,
            group: 41,
            ..attributes(90)
        })
    );
    assert_eq!(storage.attributes("/parent/directory"), Ok(attributes(90)));

    create_file(&mut storage, "/plain");
    assert_eq!(
        storage.create_file("/plain/child", Attributes::default()),
        Err(StorageError::NotFound)
    );
    storage.used_inodes = TOTAL_INODES;
    assert_eq!(
        storage.create_directory("/new", Attributes::default()),
        Err(StorageError::NoInodes)
    );
    assert_eq!(
        storage.create_directory("/parent", Attributes::default()),
        Err(StorageError::Exists)
    );
    assert_eq!(storage.stats().used_inodes, TOTAL_INODES);
}

#[test]
fn rule_4_delete_is_recursive_and_open_files_block_it() {
    let mut storage = Storage::new();
    assert_eq!(storage.delete("/"), Err(StorageError::Invalid));
    create_directory(&mut storage, "/tree");
    create_directory(&mut storage, "/tree/sub");
    create_file(&mut storage, "/tree/sub/file");
    write_file(&mut storage, "/tree/sub/file", b"contents");
    storage.take_changes();

    let handle = storage.open("/tree/sub/file", true, false).unwrap();
    assert_eq!(storage.delete("/tree"), Err(StorageError::InUse));
    assert!(storage.attributes("/tree/sub/file").is_ok());
    assert!(storage.take_changes().is_empty());
    storage.close(handle).unwrap();

    assert_eq!(storage.delete("/tree"), Ok(()));
    assert_eq!(
        storage.take_changes(),
        vec![Change::Removed {
            path: "/tree".into()
        }]
    );
    assert_eq!(
        storage.attributes("/tree/sub/file"),
        Err(StorageError::NotFound)
    );
    assert_eq!(storage.stats().used_inodes, 1);
    assert_eq!(storage.stats().used_clusters, 0);
    assert_eq!(storage.delete("/absent"), Err(StorageError::NotFound));
}

#[test]
fn rule_5_rename_checks_paths_cycles_open_files_and_type_combinations() {
    let mut storage = Storage::new();
    create_directory(&mut storage, "/a");
    create_directory(&mut storage, "/a/d");
    create_file(&mut storage, "/a/d/file");
    create_file(&mut storage, "/file");
    create_directory(&mut storage, "/dir");

    assert_eq!(storage.rename("/", "/x"), Err(StorageError::Invalid));
    assert_eq!(storage.rename("/a", "/"), Err(StorageError::Invalid));
    assert_eq!(storage.rename("/absent", "/x"), Err(StorageError::NotFound));
    assert_eq!(
        storage.rename("/a", "/absent/x"),
        Err(StorageError::NotFound)
    );
    assert_eq!(storage.rename("/a", "/file/x"), Err(StorageError::NotFound));

    let source = storage.open("/a/d/file", true, false).unwrap();
    assert_eq!(storage.rename("/a", "/a"), Ok(()));
    assert_eq!(storage.rename("/a", "/b"), Err(StorageError::Busy));
    storage.close(source).unwrap();
    assert_eq!(storage.rename("/a", "/a/d/x"), Err(StorageError::Invalid));

    create_file(&mut storage, "/target");
    let target = storage.open("/target", true, false).unwrap();
    assert_eq!(storage.rename("/file", "/target"), Err(StorageError::Busy));
    storage.close(target).unwrap();
    assert_eq!(storage.rename("/file", "/dir"), Err(StorageError::Exists));
    assert_eq!(storage.rename("/dir", "/file"), Err(StorageError::Exists));
    assert_eq!(storage.rename("/a", "/dir"), Err(StorageError::Exists));

    write_file(&mut storage, "/file", b"new");
    write_file(&mut storage, "/target", b"old");
    storage.take_changes();
    assert_eq!(storage.rename("/file", "/target"), Ok(()));
    assert_eq!(storage.attributes("/file"), Err(StorageError::NotFound));
    let handle = storage.open("/target", true, false).unwrap();
    assert_eq!(storage.read(handle, 10), Ok(b"new".to_vec()));
    storage.close(handle).unwrap();
    let changes = storage.take_changes();
    assert_eq!(changes.len(), 2);
    assert_eq!(
        changes[0],
        Change::Removed {
            path: "/file".into()
        }
    );
    assert!(matches!(&changes[1], Change::File { path, contents, .. }
        if path == "/target" && contents == b"new"));
    assert!(
        !changes
            .iter()
            .any(|change| { matches!(change, Change::Removed { path } if path == "/target") })
    );
}

#[test]
fn rule_5_rename_tree_records_parent_first_and_preserves_creation_order() {
    let mut storage = Storage::new();
    storage.create_directory("/a", attributes(1)).unwrap();
    storage.create_directory("/a/b", attributes(2)).unwrap();
    storage.create_file("/a/c", attributes(3)).unwrap();
    storage.create_file("/a/b/d", attributes(4)).unwrap();
    write_file(&mut storage, "/a/c", b"c");
    write_file(&mut storage, "/a/b/d", b"d");
    storage.take_changes();

    storage.rename("/a", "/z").unwrap();
    let changes = storage.take_changes();
    let descriptions: Vec<(&str, bool)> = changes
        .iter()
        .map(|change| match change {
            Change::Directory { path, .. } => (path.as_str(), true),
            Change::File { path, .. } | Change::SparseFile { path, .. } => (path.as_str(), false),
            Change::Removed { path } | Change::Keep { path } => (path.as_str(), false),
        })
        .collect();
    assert_eq!(
        descriptions,
        vec![
            ("/a", false),
            ("/z", true),
            ("/z/b", true),
            ("/z/b/d", false),
            ("/z/c", false),
        ]
    );
    assert_eq!(storage.read_directory("/"), Ok(vec!["z".into()]));
    assert_eq!(
        storage.read_directory("/z"),
        Ok(vec!["b".into(), "c".into()])
    );
}

#[test]
fn rule_5_rename_checks_depth_and_length_of_whole_tree_atomically() {
    let mut storage = Storage::new();
    let mut path = String::new();
    for (index, name) in ["a", "b", "c", "d", "e", "f", "g", "h"].iter().enumerate() {
        path.push('/');
        path.push_str(name);
        if index == 7 {
            create_file(&mut storage, &path);
        } else {
            create_directory(&mut storage, &path);
        }
    }
    create_directory(&mut storage, "/q");
    storage.take_changes();
    assert_eq!(storage.rename("/a", "/q/a"), Err(StorageError::TooDeep));
    assert!(storage.attributes("/a/b/c/d/e/f/g/h").is_ok());
    assert_eq!(storage.attributes("/q/a"), Err(StorageError::NotFound));
    assert!(storage.take_changes().is_empty());

    let mut storage = Storage::new();
    create_directory(&mut storage, "/a");
    create_file(&mut storage, "/a/123456789012");
    let mut parent = String::new();
    for component in [
        "aaaaaaaaaaaa",
        "bbbbbbbbbbbb",
        "cccccccccccc",
        "dddddddddddd",
    ] {
        parent.push('/');
        parent.push_str(component);
        create_directory(&mut storage, &parent);
    }
    let destination = format!("{parent}/a");
    assert!(destination.len() <= MAX_PATH_LENGTH);
    assert!(destination.len() + 13 > MAX_PATH_LENGTH);
    assert_eq!(
        storage.rename("/a", &destination),
        Err(StorageError::Invalid)
    );
    assert!(storage.attributes("/a/123456789012").is_ok());
}

#[test]
fn rule_6_read_directory_uses_creation_order_and_rejects_files() {
    let mut storage = Storage::new();
    create_directory(&mut storage, "/d");
    create_file(&mut storage, "/d/one");
    create_directory(&mut storage, "/d/two");
    create_file(&mut storage, "/d/three");
    assert_eq!(
        storage.read_directory("/d"),
        Ok(vec!["one".into(), "two".into(), "three".into()])
    );
    assert_eq!(storage.read_directory("/d/one"), Err(StorageError::Invalid));

    create_file(&mut storage, "/other");
    storage.rename("/other", "/d/other").unwrap();
    assert_eq!(
        storage.read_directory("/d"),
        Ok(vec![
            "one".into(),
            "two".into(),
            "three".into(),
            "other".into()
        ])
    );
}

#[test]
fn rule_7_attributes_are_uninterpreted_and_replaceable_even_on_root() {
    let mut storage = Storage::new();
    create_directory(&mut storage, "/d");
    create_file(&mut storage, "/d/f");
    for path in ["/", "/d", "/d/f"] {
        storage.set_attributes(path, attributes(77)).unwrap();
        assert_eq!(storage.attributes(path), Ok(attributes(77)));
    }
    let changes = storage.take_changes();
    assert_eq!(changes.len(), 5);
    assert!(matches!(changes.last(), Some(Change::File { contents, .. }) if contents.is_empty()));
}

#[test]
fn rule_8_space_usage_and_stats_account_for_files_directories_and_root() {
    let mut storage = Storage::default();
    assert_eq!(
        storage.stats(),
        Stats {
            cluster_size: 16_384,
            free_clusters: 32_512,
            used_clusters: 0,
            bad_clusters: 0,
            reserved_clusters: 256,
            free_inodes: 6_142,
            used_inodes: 1,
        }
    );
    assert_eq!(storage.usage("/"), Ok((0, 1)));

    create_directory(&mut storage, "/d");
    create_file(&mut storage, "/d/empty");
    create_file(&mut storage, "/d/one");
    create_file(&mut storage, "/d/two");
    write_file(&mut storage, "/d/one", &vec![1; CLUSTER_SIZE as usize]);
    write_file(&mut storage, "/d/two", &vec![2; CLUSTER_SIZE as usize + 1]);
    assert_eq!(storage.usage("/d/empty"), Ok((0, 1)));
    assert_eq!(storage.usage("/d/one"), Ok((1, 1)));
    assert_eq!(storage.usage("/d/two"), Ok((2, 1)));
    assert_eq!(storage.usage("/d"), Ok((3, 4)));
    assert_eq!(storage.usage("/"), Ok((3, 5)));
    let stats = storage.stats();
    assert_eq!(stats.used_clusters, 3);
    assert_eq!(stats.free_clusters, 32_509);
    assert_eq!(stats.used_inodes, 5);
    assert_eq!(stats.free_inodes, 6_138);
    assert_consistent(&storage);
}

#[test]
fn rule_9_open_checks_mode_before_limit_and_handles_are_independent() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    assert_eq!(
        storage.open("/absent", true, true),
        Err(StorageError::NotFound)
    );
    assert_eq!(storage.open("/", true, true), Err(StorageError::Denied));
    assert_eq!(storage.open("/f", false, false), Err(StorageError::Invalid));

    let mut handles = Vec::new();
    for _ in 0..MAX_OPEN_FILES {
        handles.push(storage.open("/f", true, true).unwrap());
    }
    assert_eq!(
        storage.open("/f", true, false),
        Err(StorageError::TooManyOpen)
    );
    assert_eq!(
        storage.open("/absent", true, false),
        Err(StorageError::NotFound)
    );
    assert_eq!(storage.open("/", true, false), Err(StorageError::Denied));
    assert_eq!(storage.open("/f", false, false), Err(StorageError::Invalid));
    for handle in handles {
        storage.close(handle).unwrap();
    }

    let first = storage.open("/f", true, true).unwrap();
    storage.close(first).unwrap();
    let second = storage.open("/f", true, false).unwrap();
    assert_ne!(first, second);
    storage.close(second).unwrap();
}

#[test]
fn rule_10_reads_respect_mode_position_and_end_of_file() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    write_file(&mut storage, "/f", b"abcdef");
    let write_only = storage.open("/f", false, true).unwrap();
    assert_eq!(storage.read(write_only, 1), Err(StorageError::Denied));
    storage.close(write_only).unwrap();

    let handle = storage.open("/f", true, false).unwrap();
    assert_eq!(storage.read(handle, 2), Ok(b"ab".to_vec()));
    assert_eq!(storage.position(handle), Ok((6, 2)));
    assert_eq!(storage.read(handle, 10), Ok(b"cdef".to_vec()));
    assert_eq!(storage.position(handle), Ok((6, 6)));
    assert_eq!(storage.read(handle, 10), Ok(Vec::new()));
    assert_eq!(storage.position(handle), Ok((6, 6)));
    storage.close(handle).unwrap();
}

#[test]
fn rule_11_writes_extend_overwrite_and_are_atomic_on_cluster_exhaustion() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    write_file(&mut storage, "/f", b"abcdef");
    let read_only = storage.open("/f", true, false).unwrap();
    assert_eq!(storage.write(read_only, b"x"), Err(StorageError::Denied));
    storage.close(read_only).unwrap();

    let handle = storage.open("/f", true, true).unwrap();
    assert_eq!(storage.write(handle, b""), Ok(0));
    assert_eq!(storage.position(handle), Ok((6, 0)));
    assert_eq!(storage.seek(handle, 2, Origin::Start), Ok(2));
    assert_eq!(storage.write(handle, b"XY"), Ok(2));
    assert_eq!(storage.seek(handle, 0, Origin::End), Ok(6));
    assert_eq!(storage.write(handle, b"!"), Ok(1));
    assert_eq!(storage.position(handle), Ok((7, 7)));
    storage.close(handle).unwrap();
    let handle = storage.open("/f", true, false).unwrap();
    assert_eq!(storage.read(handle, 20), Ok(b"abXYef!".to_vec()));
    storage.close(handle).unwrap();

    let before = storage.clone();
    storage.used_clusters = USABLE_CLUSTERS;
    let handle = storage.open("/f", true, true).unwrap();
    assert_eq!(storage.seek(handle, 0, Origin::End), Ok(7));
    assert_eq!(
        storage.write(handle, &vec![0; CLUSTER_SIZE as usize]),
        Err(StorageError::NoClusters)
    );
    assert_eq!(storage.position(handle), Ok((7, 7)));
    assert_eq!(storage.read(handle, 0), Ok(Vec::new()));
    storage.close(handle).unwrap();
    assert!(matches!(
        (&storage.entry(1).kind, &before.entry(1).kind),
        (EntryKind::File(after), EntryKind::File(original))
            if after.contents == original.contents && !after.dirty
    ));
    assert!(storage.take_changes().iter().all(|change| {
        !matches!(change, Change::File { contents, .. } if contents == b"abXYef!more")
    }));
}

#[test]
fn rule_12_seek_uses_all_origins_and_leaves_position_on_errors() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    write_file(&mut storage, "/f", b"12345");
    let handle = storage.open("/f", true, false).unwrap();
    assert_eq!(storage.seek(handle, 2, Origin::Start), Ok(2));
    assert_eq!(storage.seek(handle, 1, Origin::Current), Ok(3));
    assert_eq!(storage.seek(handle, -1, Origin::End), Ok(4));
    assert_eq!(
        storage.seek(handle, 1, Origin::End),
        Err(StorageError::Invalid)
    );
    assert_eq!(storage.position(handle), Ok((5, 4)));
    assert_eq!(
        storage.seek(handle, -5, Origin::Current),
        Err(StorageError::Invalid)
    );
    assert_eq!(storage.position(handle), Ok((5, 4)));
    assert_eq!(storage.seek(handle, 0, Origin::End), Ok(5));
    storage.close(handle).unwrap();
}

#[test]
fn rule_13_every_handle_operation_rejects_unknown_or_closed_handles() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    let handle = storage.open("/f", true, true).unwrap();
    storage.close(handle).unwrap();
    assert_eq!(storage.close(handle), Err(StorageError::Invalid));
    assert_eq!(storage.read(handle, 1), Err(StorageError::Invalid));
    assert_eq!(storage.write(handle, b"x"), Err(StorageError::Invalid));
    assert_eq!(
        storage.seek(handle, 0, Origin::Start),
        Err(StorageError::Invalid)
    );
    assert_eq!(storage.position(handle), Err(StorageError::Invalid));
    let unknown = Handle(u32::MAX);
    assert_eq!(storage.close(unknown), Err(StorageError::Invalid));
    assert_eq!(storage.position(unknown), Err(StorageError::Invalid));
}

#[test]
fn rule_14_changes_are_ordered_and_writes_flush_only_on_last_close() {
    let mut storage = Storage::new();
    storage.create_directory("/d", attributes(1)).unwrap();
    storage.create_file("/d/f", attributes(2)).unwrap();
    let changes = storage.take_changes();
    assert_eq!(changes.len(), 2);
    assert!(matches!(&changes[0], Change::Directory { path, .. } if path == "/d"));
    assert!(matches!(&changes[1], Change::File { path, contents, .. }
        if path == "/d/f" && contents.is_empty()));
    assert!(storage.take_changes().is_empty());

    let first = storage.open("/d/f", true, true).unwrap();
    let second = storage.open("/d/f", true, true).unwrap();
    storage.write(first, b"abc").unwrap();
    storage.close(first).unwrap();
    assert!(storage.take_changes().is_empty());
    assert_eq!(storage.seek(second, 0, Origin::End), Ok(3));
    storage.write(second, b"d").unwrap();
    assert!(storage.take_changes().is_empty());
    storage.close(second).unwrap();
    let changes = storage.take_changes();
    assert_eq!(changes.len(), 1);
    assert!(matches!(&changes[0], Change::File { path, contents, .. }
        if path == "/d/f" && contents == b"abcd"));

    let handle = storage.open("/d/f", true, true).unwrap();
    storage.close(handle).unwrap();
    assert!(storage.take_changes().is_empty());

    let handle = storage.open("/d/f", true, true).unwrap();
    storage.write(handle, b"z").unwrap();
    storage.set_attributes("/d/f", attributes(9)).unwrap();
    assert!(storage.take_changes().is_empty());
    storage.close(handle).unwrap();
    let changes = storage.take_changes();
    assert_eq!(changes.len(), 1);
    assert!(
        matches!(&changes[0], Change::File { attributes: a, contents, .. }
        if *a == attributes(9) && contents == b"zbcd")
    );
    assert!(storage.take_changes().is_empty());
}

#[test]
fn rule_14_several_handles_share_writes_but_not_positions() {
    let mut storage = Storage::new();
    create_file(&mut storage, "/f");
    let first = storage.open("/f", true, true).unwrap();
    let second = storage.open("/f", true, true).unwrap();
    storage.write(first, b"abc").unwrap();
    assert_eq!(storage.position(first), Ok((3, 3)));
    assert_eq!(storage.position(second), Ok((3, 0)));
    assert_eq!(storage.read(second, 3), Ok(b"abc".to_vec()));
    storage.close(first).unwrap();
    storage.close(second).unwrap();
}

#[test]
fn rule_15_import_creates_parents_replaces_and_never_records_changes() {
    let mut storage = Storage::new();
    storage
        .import(Change::File {
            path: "/a/b/file".into(),
            attributes: attributes(5),
            contents: b"one".to_vec(),
        })
        .unwrap();
    assert_eq!(storage.attributes("/a"), Ok(Attributes::default()));
    assert_eq!(storage.attributes("/a/b"), Ok(Attributes::default()));
    assert_eq!(storage.attributes("/a/b/file"), Ok(attributes(5)));
    assert!(storage.take_changes().is_empty());

    storage
        .import(Change::File {
            path: "/a/b/file".into(),
            attributes: attributes(6),
            contents: b"two".to_vec(),
        })
        .unwrap();
    storage
        .import(Change::Directory {
            path: "/a".into(),
            attributes: attributes(7),
        })
        .unwrap();
    storage
        .import(Change::Directory {
            path: "/".into(),
            attributes: attributes(8),
        })
        .unwrap();
    assert_eq!(storage.attributes("/a"), Ok(attributes(7)));
    assert_eq!(storage.attributes("/"), Ok(attributes(8)));
    assert_eq!(
        storage.import(Change::File {
            path: "/".into(),
            attributes: Attributes::default(),
            contents: Vec::new(),
        }),
        Err(StorageError::Exists)
    );
    assert_eq!(
        storage.import(Change::Directory {
            path: "/a/b/file".into(),
            attributes: Attributes::default(),
        }),
        Err(StorageError::Exists)
    );
    assert_eq!(
        storage.import(Change::File {
            path: "/a".into(),
            attributes: Attributes::default(),
            contents: Vec::new(),
        }),
        Err(StorageError::Exists)
    );

    let handle = storage.open("/a/b/file", true, false).unwrap();
    assert_eq!(
        storage.import(Change::File {
            path: "/a/b/file".into(),
            attributes: Attributes::default(),
            contents: b"busy".to_vec(),
        }),
        Err(StorageError::Busy)
    );
    assert_eq!(
        storage.import(Change::Removed { path: "/a".into() }),
        Err(StorageError::InUse)
    );
    storage.close(handle).unwrap();
    assert_eq!(
        storage.import(Change::Removed {
            path: "/a/b/file".into()
        }),
        Ok(())
    );
    assert_eq!(
        storage.import(Change::Removed {
            path: "/a/b/file".into()
        }),
        Ok(())
    );
    create_file(&mut storage, "/plain");
    storage.take_changes();
    assert_eq!(
        storage.import(Change::Removed {
            path: "/plain/child".into()
        }),
        Err(StorageError::NotFound)
    );
    assert!(storage.take_changes().is_empty());
    assert_consistent(&storage);
}

#[test]
fn rule_15_import_limit_errors_do_not_create_parents() {
    let mut storage = Storage::new();
    storage.used_inodes = TOTAL_INODES;
    assert_eq!(
        storage.import(Change::Directory {
            path: "/new/child".into(),
            attributes: Attributes::default(),
        }),
        Err(StorageError::NoInodes)
    );
    assert_eq!(storage.attributes("/new"), Err(StorageError::NotFound));

    let mut storage = Storage::new();
    storage.used_clusters = USABLE_CLUSTERS;
    assert_eq!(
        storage.import(Change::File {
            path: "/new/child".into(),
            attributes: Attributes::default(),
            contents: vec![1],
        }),
        Err(StorageError::NoClusters)
    );
    assert_eq!(storage.attributes("/new"), Err(StorageError::NotFound));
}

#[test]
fn rule_16_random_operations_remain_consistent_and_do_not_panic() {
    let paths = [
        "/a", "/b", "/c", "/a/a", "/a/b", "/a/c", "/b/a", "/b/b", "/a/a/a", "/a/a/b", "/f", "/a/f",
        "/b/f",
    ];
    let mut storage = Storage::new();
    let mut handles = Vec::new();
    let mut random = 0x4d59_5df4_d0f3_3173_u64;

    for step in 0..600 {
        random = random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let operation = (random >> 32) % 18;
        let path = paths[((random >> 16) as usize) % paths.len()];
        let other = paths[((random >> 8) as usize) % paths.len()];
        match operation {
            0 => {
                let _ = storage.create_directory(path, attributes(step));
            }
            1 => {
                let _ = storage.create_file(path, attributes(step));
            }
            2 => {
                let _ = storage.delete(path);
            }
            3 => {
                let _ = storage.read_directory(path);
            }
            4 => {
                let _ = storage.attributes(path);
            }
            5 => {
                let _ = storage.set_attributes(path, attributes(step));
            }
            6 => {
                let _ = storage.usage(path);
            }
            7 => {
                if let Ok(handle) = storage.open(path, random & 1 != 0, random & 2 != 0) {
                    handles.push(handle);
                }
            }
            8 => {
                if !handles.is_empty() {
                    let index = random as usize % handles.len();
                    let handle = handles.swap_remove(index);
                    let _ = storage.close(handle);
                }
            }
            9 => {
                if !handles.is_empty() {
                    let handle = handles[random as usize % handles.len()];
                    let _ = storage.read(handle, (random >> 24) as u32 % 40);
                }
            }
            10 => {
                if !handles.is_empty() {
                    let handle = handles[random as usize % handles.len()];
                    let data = [random as u8, (random >> 8) as u8, (random >> 16) as u8];
                    let _ = storage.write(handle, &data[..random as usize % 4]);
                }
            }
            11 => {
                if !handles.is_empty() {
                    let handle = handles[random as usize % handles.len()];
                    let origin = match random % 3 {
                        0 => Origin::Start,
                        1 => Origin::Current,
                        _ => Origin::End,
                    };
                    let _ = storage.seek(handle, (random >> 32) as i32 % 9 - 4, origin);
                }
            }
            12 => {
                if !handles.is_empty() {
                    let handle = handles[random as usize % handles.len()];
                    let _ = storage.position(handle);
                }
            }
            13 => {
                let _ = storage.rename(path, other);
            }
            14 => {
                let _ = storage.import(Change::Directory {
                    path: path.into(),
                    attributes: attributes(step),
                });
            }
            15 => {
                let _ = storage.import(Change::File {
                    path: path.into(),
                    attributes: attributes(step),
                    contents: vec![random as u8; random as usize % 24],
                });
            }
            16 => {
                let _ = storage.import(Change::Removed { path: path.into() });
            }
            _ => {
                let _ = storage.take_changes();
            }
        }
        assert_consistent(&storage);
    }
    for handle in handles {
        let _ = storage.close(handle);
    }
    assert_consistent(&storage);
}

#[test]
fn clone_preserves_open_handles_with_independent_contents() {
    let mut original = Storage::new();
    create_file(&mut original, "/f");
    write_file(&mut original, "/f", b"old");
    let handle = original.open("/f", true, true).unwrap();
    original.seek(handle, 0, Origin::End).unwrap();
    let mut cloned = original.clone();

    cloned.write(handle, b"-new").unwrap();
    assert_eq!(cloned.position(handle), Ok((7, 7)));
    assert_eq!(original.position(handle), Ok((3, 3)));
    original.close(handle).unwrap();
    cloned.close(handle).unwrap();

    let original_handle = original.open("/f", true, false).unwrap();
    let cloned_handle = cloned.open("/f", true, false).unwrap();
    assert_eq!(original.read(original_handle, 20), Ok(b"old".to_vec()));
    assert_eq!(cloned.read(cloned_handle, 20), Ok(b"old-new".to_vec()));
    original.close(original_handle).unwrap();
    cloned.close(cloned_handle).unwrap();
    assert_consistent(&original);
    assert_consistent(&cloned);
}
