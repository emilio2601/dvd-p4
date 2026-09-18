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
        let _ = Highlights::parse(&bytes[..979]);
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
        let _ = manager.first_play();
        let _ = manager.menus();
    }
    if let Ok(set) = dvd_p4_dvd_ifo::TitleSet::parse(bytes) {
        let _ = set.menus();
        if let Ok(count) = set.subtitle_count() {
            for n in 0..count {
                let _ = set.subtitle(n);
            }
        }
    }
});
