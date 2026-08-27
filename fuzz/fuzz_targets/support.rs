#[derive(Clone, Copy, Debug)]
pub enum ChunkPlan {
    Whole,
    OneByte,
    Variable(u64),
}

pub fn plans(bytes: &[u8]) -> [ChunkPlan; 3] {
    [
        ChunkPlan::Whole,
        ChunkPlan::OneByte,
        ChunkPlan::Variable(partition_seed(bytes)),
    ]
}

pub fn chunks(bytes: &[u8], plan: ChunkPlan) -> Chunks<'_> {
    Chunks {
        bytes,
        plan,
        position: 0,
    }
}

pub struct Chunks<'a> {
    bytes: &'a [u8],
    plan: ChunkPlan,
    position: usize,
}

impl<'a> Iterator for Chunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.position == self.bytes.len() {
            return None;
        }

        let width = match &mut self.plan {
            ChunkPlan::Whole => self.bytes.len(),
            ChunkPlan::OneByte => 1,
            ChunkPlan::Variable(state) => {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                usize::try_from((*state >> 32) % 4_096 + 1)
                    .expect("a chunk width of at most 4096 fits usize")
            }
        };
        let end = self.position.saturating_add(width).min(self.bytes.len());
        let chunk = &self.bytes[self.position..end];
        self.position = end;
        Some(chunk)
    }
}

fn partition_seed(bytes: &[u8]) -> u64 {
    bytes.iter().enumerate().fold(
        0xcbf2_9ce4_8422_2325_u64
            ^ u64::try_from(bytes.len()).expect("the capped fuzz input length fits u64"),
        |state, (index, byte)| {
            let mixed = state
                .rotate_left(5)
                .wrapping_add(u64::try_from(index).expect("the capped fuzz index fits u64"))
                ^ u64::from(*byte);
            mixed.wrapping_mul(0x0000_0100_0000_01b3)
        },
    )
}
