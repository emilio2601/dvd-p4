#![no_main]

mod support;

use dvd_p4_mpeg2::{DecodeLimits, Mpeg2HeaderParser};
use libfuzzer_sys::fuzz_target;

use support::{ChunkPlan, chunks, plans};

#[derive(Debug, Eq, PartialEq)]
struct Observation {
    events: Vec<String>,
    result: Result<(), String>,
}

fuzz_target!(|input: &[u8]| {
    let bytes = &input[..input.len().min(128 * 1_024)];
    let expected = observe(bytes, ChunkPlan::Whole);
    for plan in plans(bytes).into_iter().skip(1) {
        assert_eq!(observe(bytes, plan), expected, "chunk plan {plan:?}");
    }
});

fn observe(bytes: &[u8], plan: ChunkPlan) -> Observation {
    let limits = DecodeLimits {
        max_unit_bytes: 64 * 1_024,
        ..DecodeLimits::default()
    };
    let mut parser = Mpeg2HeaderParser::new(limits);
    let mut events = Vec::new();
    for chunk in chunks(bytes, plan) {
        if let Err(error) = parser.push(chunk, |event| events.push(format!("{event:?}"))) {
            return Observation {
                events,
                result: Err(format!("{error:?}")),
            };
        }
    }
    let result = parser
        .finish(|event| events.push(format!("{event:?}")))
        .map_err(|error| format!("{error:?}"));
    Observation { events, result }
}
