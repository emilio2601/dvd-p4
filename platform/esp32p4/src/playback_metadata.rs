//! Session-owned IFO storage. Format sources: `docs/DVD_FORMATS.md`.
use super::{LinkUdf, PlaybackBackend, PsramBuffer, SessionFailure, UdfFile, read_proxy_ifo};
use dvd_p4_playback::navigation::Domain;
use dvd_p4_udf::MountMetadata;
use std::{collections::VecDeque, sync::Arc};

/// Exact IFO bytes backed by a sector-aligned platform allocation.
#[derive(Clone)]
pub(super) struct IfoBytes {
    storage: Arc<PsramBuffer>,
    length: usize,
}
impl AsRef<[u8]> for IfoBytes {
    fn as_ref(&self) -> &[u8] {
        &self.storage.as_ref().as_ref()[..self.length]
    }
}
impl IfoBytes {
    fn allocated(&self) -> usize {
        self.storage.as_ref().as_ref().len()
    }
}

// Keep retained metadata below the frame-pool and overlay PSRAM budget.
const RETAINED_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Cache {
    generation: Option<u64>,
    capacity: Option<u64>,
    pub(super) mount: Option<MountMetadata>,
    pub(super) vobs: Option<(Domain, [Option<UdfFile>; 9])>,
    entries: VecDeque<(u8, IfoBytes)>,
    retained: usize,
}
impl Cache {
    pub(super) const fn new() -> Self {
        Self {
            generation: None,
            capacity: None,
            mount: None,
            vobs: None,
            entries: VecDeque::new(),
            retained: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.retained = 0;
        self.generation = None;
        self.capacity = None;
        self.mount = None;
        self.vobs = None;
    }

    pub(super) fn prepare(&mut self, generation: u64, capacity: Option<u64>) {
        if self.generation != Some(generation) || self.capacity != capacity {
            self.clear();
            self.generation = Some(generation);
            self.capacity = capacity;
        }
    }

    fn lookup(&mut self, generation: u64, set: u8) -> Option<IfoBytes> {
        if self.generation != Some(generation) {
            self.clear();
            self.generation = Some(generation);
        }
        let index = self.entries.iter().position(|(key, _)| *key == set)?;
        let entry = self.entries.remove(index).expect("matched cache entry");
        let bytes = entry.1.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    fn retain(&mut self, set: u8, bytes: IfoBytes) {
        let allocated = bytes.allocated();
        if allocated > RETAINED_LIMIT {
            return;
        }
        while self.retained + allocated > RETAINED_LIMIT {
            let (_, oldest) = self.entries.pop_front().expect("nonempty bounded cache");
            self.retained -= oldest.allocated();
        }
        self.retained += allocated;
        self.entries.push_back((set, bytes));
    }

    /// Zero selects VIDEO_TS.IFO. Other keys select VTS_nn_0.IFO.
    pub(super) fn load<B: PlaybackBackend>(
        &mut self,
        udf: &mut LinkUdf<'_, B>,
        set: u8,
    ) -> Result<IfoBytes, SessionFailure> {
        self.load_file(udf, set, None)
    }

    pub(super) fn load_file<B: PlaybackBackend>(
        &mut self,
        udf: &mut LinkUdf<'_, B>,
        set: u8,
        file: Option<UdfFile>,
    ) -> Result<IfoBytes, SessionFailure> {
        let generation = udf.device_mut().transport_mut().media_generation();
        if let Some(bytes) = self.lookup(generation, set) {
            return Ok(bytes);
        }
        let name = if set == 0 {
            "VIDEO_TS.IFO".to_owned()
        } else {
            format!("VTS_{set:02}_0.IFO")
        };
        let (storage, length) = match read_proxy_ifo(udf, &name, file) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.clear();
                return Err(error);
            }
        };
        if udf.device_mut().transport_mut().media_generation() != generation {
            self.clear();
            return Err(SessionFailure::Media(
                "media changed during IFO read".into(),
            ));
        }
        let bytes = IfoBytes {
            storage: Arc::new(storage),
            length,
        };
        self.retain(set, bytes.clone());
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(size: usize, value: u8) -> IfoBytes {
        let mut storage = PsramBuffer::try_allocate(size).unwrap();
        storage.as_mut()[0] = value;
        IfoBytes {
            storage: Arc::new(storage),
            length: 1,
        }
    }

    #[test]
    fn retained_budget_uses_allocation_size_and_preserves_live_borrows() {
        let mut cache = Cache::new();
        assert!(cache.lookup(4, 0).is_none());
        let first = bytes(RETAINED_LIMIT / 2, 11);
        cache.retain(0, first.clone());
        cache.retain(1, bytes(RETAINED_LIMIT / 2, 22));
        assert_eq!(cache.lookup(4, 0).unwrap().as_ref(), &[11]);
        cache.retain(2, bytes(RETAINED_LIMIT / 2, 33));
        assert!(cache.lookup(4, 1).is_none());
        assert_eq!(cache.retained, RETAINED_LIMIT);
        assert!(cache.lookup(5, 0).is_none());
        assert_eq!(cache.retained, 0);
        assert_eq!(first.as_ref(), &[11]);
    }

    #[test]
    fn oversized_storage_is_not_retained() {
        let mut cache = Cache::new();
        cache.lookup(1, 0);
        cache.retain(1, bytes(RETAINED_LIMIT + 2048, 7));
        assert!(cache.lookup(1, 1).is_none());
        assert_eq!(cache.retained, 0);
    }
}
