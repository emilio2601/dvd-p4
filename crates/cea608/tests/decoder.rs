//! Independent command words and expected cells from FCC 15.119 (2011).
use dvd_p4_cea608::{Cell, Decoder, Field, Packet};
fn parity(b: u8) -> u8 {
    if b.count_ones().is_multiple_of(2) {
        b | 128
    } else {
        b
    }
}
fn pair(d: &mut Decoder, field: usize, a: u8, b: u8) {
    d.push(field, [parity(a), parity(b)]);
}
#[test]
fn pop_on_duplicate_commands_and_channel_isolation() {
    let mut storage = core::mem::MaybeUninit::uninit();
    let d = Decoder::initialize(&mut storage);
    pair(d, 0, 0x14, 0x20);
    pair(d, 0, 0x14, 0x20);
    pair(d, 0, 0x14, 0x70);
    pair(d, 0, b'H', b'i');
    assert!(d.screens()[0].iter().all(|c| c.glyph == '\0'));
    pair(d, 0, 0x14, 0x2f);
    pair(d, 0, 0x14, 0x2f);
    assert_eq!(d.screens()[0][448].glyph, 'H');
    assert_eq!(d.screens()[0][449].glyph, 'i');
    pair(d, 0, 0x1c, 0x29);
    pair(d, 0, b'C', b'2');
    pair(d, 1, 0x14, 0x29);
    pair(d, 1, b'C', b'3');
    pair(d, 1, 0x1c, 0x29);
    pair(d, 1, b'C', b'4');
    for n in 1..4 {
        assert_eq!(d.screens()[n][448].glyph, 'C');
    }
    assert_eq!(d.screens()[0][448].glyph, 'H');
    pair(d, 0, 0x14, 0x2c);
    assert_eq!(d.screens()[0], [Cell::EMPTY; 480]);
}
#[test]
fn paint_roll_move_indent_and_erase() {
    let mut d = Decoder::default();
    pair(&mut d, 0, 0x14, 0x29);
    pair(&mut d, 0, 0x11, 0x52); // Row 1, column 5.
    pair(&mut d, 0, b'A', b'B');
    assert_eq!(d.screens()[0][4].glyph, 'A');
    pair(&mut d, 0, 0x14, 0x21);
    assert_eq!(d.screens()[0][5].glyph, '\0');
    pair(&mut d, 0, 0x14, 0x25);
    pair(&mut d, 0, b'O', b'N');
    pair(&mut d, 0, 0x14, 0x2d);
    pair(&mut d, 0, b'T', b'W');
    assert_eq!(d.screens()[0][416].glyph, 'O');
    assert_eq!(d.screens()[0][448].glyph, 'T');
    pair(&mut d, 0, 0x15, 0x40); // Move base to row 5, preserving window.
    assert_eq!(d.screens()[0][96].glyph, 'O');
    assert_eq!(d.screens()[0][128].glyph, 'T');
    pair(&mut d, 0, 0x14, 0x24);
    assert_eq!(d.screens()[0][128].glyph, '\0');
}
#[test]
fn parity_text_xds_and_attributes() {
    let mut d = Decoder::default();
    pair(&mut d, 0, 0x14, 0x29);
    d.push(0, [0, 0]);
    assert_eq!(d.screens()[0], [Cell::EMPTY; 480]);
    pair(&mut d, 0, 0x11, 0x29);
    pair(&mut d, 0, b'A', 0);
    assert_eq!(d.screens()[0][449].colour, 4);
    assert!(d.screens()[0][449].underline);
    pair(&mut d, 0, 0x11, 0x37);
    assert_eq!(d.screens()[0][450].glyph, '♪');
    pair(&mut d, 0, 0x14, 0x2b);
    pair(&mut d, 0, b'N', b'O');
    assert_eq!(d.screens()[0][451].glyph, '\0');
    pair(&mut d, 1, 1, 3);
    pair(&mut d, 1, b'N', b'O');
    pair(&mut d, 1, 15, 0);
    assert_eq!(d.screens()[2], [Cell::EMPTY; 480]);
}
#[test]
fn dvd_packet_fields_extra_field_identical_tags_and_padding() {
    let b = include_bytes!("../../../testdata/generated/captions/ordinary.bin");
    let p = Packet::parse(b).unwrap().unwrap();
    assert_eq!(p.fields().len(), 4);
    assert_eq!(
        p.fields()[2],
        Field {
            index: 0,
            pair: [0xc8, 0x49]
        }
    );
    for n in 2..b.len() {
        assert!(Packet::parse(&b[..n]).is_err());
    }
    let extra = Packet::parse(include_bytes!(
        "../../../testdata/generated/captions/extra.bin"
    ))
    .unwrap()
    .unwrap();
    assert_eq!(extra.fields().len(), 5);
    assert_eq!(
        extra.fields()[4],
        Field {
            index: 0,
            pair: [0xd3, 0xd9]
        }
    );
    let reverse = Packet::parse(include_bytes!(
        "../../../testdata/generated/captions/reverse.bin"
    ))
    .unwrap()
    .unwrap();
    assert_eq!(reverse.fields()[0].index, 1);
    assert_eq!(reverse.fields()[1].index, 0);
    let mut reverse_identical = *include_bytes!("../../../testdata/generated/captions/reverse.bin");
    reverse_identical[5] = 0xff;
    assert_eq!(
        Packet::parse(&reverse_identical).unwrap().unwrap().fields(),
        reverse.fields()
    );
    let single = Packet::parse(include_bytes!(
        "../../../testdata/generated/captions/single.bin"
    ))
    .unwrap()
    .unwrap();
    assert_eq!(
        single.fields(),
        [Field {
            index: 0,
            pair: [0x94, 0x29]
        }]
    );
    let maximum = Packet::parse(include_bytes!(
        "../../../testdata/generated/captions/maximum.bin"
    ))
    .unwrap()
    .unwrap();
    assert_eq!(maximum.fields().len(), 63);
    assert_eq!(maximum.fields()[62].index, 0);
    assert!(
        Packet::parse(&include_bytes!("../../../testdata/generated/captions/maximum.bin")[..193])
            .is_err()
    );
    assert!(Packet::parse(b"not CC").unwrap().is_none());
    for (at, value) in [(3, 0), (4, 0xc4), (5, 0xfe), (8, 0xff), (11, 0xfd)] {
        let mut bad = b.to_vec();
        bad[at] = value;
        assert!(Packet::parse(&bad).is_err());
    }
    let mut bad_padding = b.to_vec();
    bad_padding.push(1);
    assert!(Packet::parse(&bad_padding).is_err());
    assert!(
        Packet::parse(&[0x43, 0x43, 1, 0xf8, 0])
            .unwrap()
            .unwrap()
            .fields()
            .is_empty()
    );
}
#[test]
fn generated_caption_fixtures_are_reproducible() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(
        std::process::Command::new("python3")
            .args(["tools/menus/caption-fixtures.py", "--check"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
}
