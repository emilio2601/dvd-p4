use dvd_p4_css::{
    AuthKind, KeyCache, KeyError, KeyRange, authenticate, decrypt_disc_key, decrypt_title_key,
    descramble, is_scrambled, unlock_disc_key,
};

#[test]
fn independent_authentication_all_variants() {
    for vector in include_bytes!("fixtures/auth.bin").chunks_exact(17) {
        let kind = match vector[0] {
            0 => AuthKind::Key1,
            1 => AuthKind::Key2,
            _ => AuthKind::Bus,
        };
        assert_eq!(
            authenticate(kind, vector[1], vector[2..12].try_into().unwrap()).unwrap(),
            vector[12..]
        );
    }
    assert_eq!(
        authenticate(AuthKind::Key1, 32, &[0; 10]),
        Err(KeyError::Variant)
    );
}
#[test]
fn independent_forward_key_encryption() {
    for v in include_bytes!("fixtures/keys.bin").chunks_exact(25) {
        assert_eq!(
            decrypt_disc_key(v[..5].try_into().unwrap(), v[15..20].try_into().unwrap()),
            v[5..10]
        );
        assert_eq!(
            decrypt_title_key(v[5..10].try_into().unwrap(), v[20..25].try_into().unwrap()),
            v[10..15]
        );
    }
    assert_eq!(
        unlock_disc_key(
            include_bytes!("fixtures/disc.bin"),
            &[[0xa1, 0xb2, 0xc3, 0xd4, 0xe5]]
        ),
        Some([0x19, 0x28, 0x37, 0x46, 0x55])
    );
    assert_eq!(
        unlock_disc_key(include_bytes!("fixtures/disc.bin"), &[[0; 5]]),
        None
    );
}
#[test]
fn supplied_key_sector_path_and_generation_boundaries() {
    let mut cache = KeyCache::<2>::new(9);
    cache.supply("200-202:123456789a").unwrap();
    let mut sector = *include_bytes!("fixtures/sector.css");
    assert!(is_scrambled(&sector));
    assert_eq!(
        cache.decrypt(199, &mut sector),
        Err(KeyError::Missing { lba: 199 })
    );
    cache.decrypt(201, &mut sector).unwrap();
    assert_eq!(sector, *include_bytes!("fixtures/sector.clear"));
    descramble(&mut sector, [1; 5]);
    assert_eq!(sector, *include_bytes!("fixtures/sector.clear"));
    let mut sector = *include_bytes!("fixtures/sector.css");
    assert_eq!(
        cache.decrypt(202, &mut sector),
        Err(KeyError::Missing { lba: 202 })
    );
    cache.invalidate(10);
    assert_eq!(
        cache.decrypt(200, &mut sector),
        Err(KeyError::Missing { lba: 200 })
    );
    cache.supply("0-1:123456789a").unwrap();
    assert_eq!(
        cache.supply("3-4:123456789a,0-2:123456789a"),
        Err(KeyError::Range)
    );
    assert_eq!(cache.key(3), None); // Failed configuration is atomic.
    assert_eq!(
        cache.insert(KeyRange {
            start: 1,
            end: 1,
            key: [0; 5]
        }),
        Err(KeyError::Range)
    );
    assert_eq!(cache.decrypt(0, &mut [0; 1]), Err(KeyError::Alignment));
}

#[test]
fn checked_in_generator_reproduces_every_fixture() {
    let status = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/css/generate.py"
        ))
        .arg("--check")
        .status()
        .expect("Python 3 is required for the CSS fixture check");
    assert!(status.success());
}
