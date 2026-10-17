#![no_main]
use libfuzzer_sys::fuzz_target;
fuzz_target!(|bytes: &[u8]| {
    use dvd_p4_dvd_menu::{
        nav::{Highlights, Nav},
        spu::Unit,
        vm::Machine,
    };
    let _ = Nav::sector(bytes);
    if bytes.len() >= 979 {
        if let Ok(highlights) = Highlights::parse(&bytes[..979]) {
            for number in [
                0,
                u16::from(bytes[0]),
                u16::from_be_bytes([bytes[0], bytes[1]]),
                u16::MAX,
            ] {
                if let Some(button) = highlights.numeric_button(number) {
                    assert!(button > 0 && button <= highlights.numeric_count);
                    assert!(highlights.button(button).is_some());
                }
            }
        }
    }
    let mut machine = Machine::default();
    let commands = bytes.as_chunks::<8>().0;
    if commands.len() <= 128 {
        let _ = machine.run(commands);
    }
    if let Ok(unit) = Unit::parse(bytes) {
        if let Ok(state) = unit.state(u64::MAX) {
            let mut pixels = vec![0; 720 * 576];
            let _ = unit.pixels(state, &mut pixels);
        }
    }
    if let Ok(manager) = dvd_p4_dvd_ifo::VideoManager::parse(bytes) {
        for title in 1..=manager.title_count() {
            manager.title(title).unwrap();
        }
        let _ = manager.first_play();
        let _ = manager.menus();
    }
    if let Ok(set) = dvd_p4_dvd_ifo::TitleSet::parse(bytes) {
        for title in 1..=set.title_count() {
            for chapter in 1..=set.chapter_count(title).unwrap() {
                let chapter = set.chapter(title, chapter).unwrap();
                let pgc = set.pgc(chapter.pgc).unwrap();
                let cell = pgc.program_cell(chapter.program).unwrap();
                pgc.cell(u16::from(cell)).unwrap();
            }
        }
        let _ = set.menus();
        if let Ok(count) = set.subtitle_count() {
            for n in 0..count {
                let _ = set.subtitle(n);
            }
        }
    }
});
