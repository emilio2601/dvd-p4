//! Independent command words and expected cells from FCC 15.119 (2011).
use dvd_p4_cea608::{Cell, Decoder, Packet};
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
    let mut d = Decoder::default();
    pair(&mut d, 0, 0x14, 0x20);
    pair(&mut d, 0, 0x14, 0x20);
    pair(&mut d, 0, 0x14, 0x70);
    pair(&mut d, 0, b'H', b'i');
    assert!(d.screens()[0].iter().all(|c| c.glyph == '\0'));
    pair(&mut d, 0, 0x14, 0x2f);
    pair(&mut d, 0, 0x14, 0x2f);
    assert_eq!(d.screens()[0][448].glyph, 'H');
    assert_eq!(d.screens()[0][449].glyph, 'i');
    pair(&mut d, 0, 0x1c, 0x29);
    pair(&mut d, 0, b'C', b'2');
    pair(&mut d, 1, 0x14, 0x29);
    pair(&mut d, 1, b'C', b'3');
    pair(&mut d, 1, 0x1c, 0x29);
    pair(&mut d, 1, b'C', b'4');
    for n in 1..4 {
        assert_eq!(d.screens()[n][448].glyph, 'C');
    }
    assert_eq!(d.screens()[0][448].glyph, 'H');
    pair(&mut d, 0, 0x14, 0x2c);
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
fn dvd_packet_fields_count_truncation_and_padding() {
    let b = [
        0x43, 0x43, 1, 0xf8, 0x84, 0xff, 0x94, 0x20, 0xfe, 0x80, 0x80, 0xff, 0xc8, 0x49, 0xfe,
        0x80, 0x80,
    ];
    let p = Packet::parse(&b).unwrap().unwrap();
    assert_eq!(p.frames, 2);
    assert_eq!(p.frame(1), [Some([0xc8, 0x49]), Some([0x80, 0x80])]);
    for n in 2..b.len() {
        assert!(Packet::parse(&b[..n]).is_err());
    }
    let mut truncated = b[..14].to_vec();
    truncated[4] = 0x85;
    assert_eq!(
        Packet::parse(&truncated).unwrap().unwrap().frame(1)[1],
        None
    );
    let reverse = [
        0x43, 0x43, 1, 0xf8, 2, 0xfe, 0x80, 0x80, 0xff, 0x94, 0x20, 0, 0,
    ];
    assert_eq!(
        Packet::parse(&reverse).unwrap().unwrap().frame(0)[0],
        Some([0x94, 0x20])
    );
    assert!(Packet::parse(b"not CC").unwrap().is_none());
    let mut bad = b;
    bad[5] = 0xfe;
    assert!(Packet::parse(&bad).is_err());
}
#[test]
fn arbitrary_pairs_remain_bounded() {
    let mut d = Decoder::default();
    let mut n = 17_u32;
    for _ in 0..20000 {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let b = n.to_le_bytes();
        d.push(usize::from(b[0] & 3), [b[1], b[2]]);
    }
}
