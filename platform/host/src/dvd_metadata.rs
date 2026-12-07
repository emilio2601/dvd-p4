//! Session-owned DVD metadata. No decoded media or CSS keys are retained here.
use crate::{
    dvd_navigation::Domain,
    dvd_probe::{read_ifo, vob_files},
    dvd_source::DvdBlockDevice,
};
use dvd_p4_media_io::BlockDevice;
use dvd_p4_playback::vob_route;
use dvd_p4_udf::{UdfFile, UdfReader};
use std::{
    io,
    sync::{Arc, Mutex},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) type Shared = Arc<Mutex<Cache>>;
const IFO_LIMIT: usize = 32 * 1024 * 1024;
#[derive(Default)]
pub(crate) struct Cache {
    identity: Option<(u64, Option<u64>)>,
    ifos: Vec<(u8, Arc<[u8]>)>,
    vobs: Vec<(Domain, Vec<UdfFile>)>,
    retained: usize,
}
impl Cache {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
    fn bind(&mut self, generation: u64, capacity: Option<u64>) {
        if self.identity != Some((generation, capacity)) {
            self.clear();
            self.identity = Some((generation, capacity));
        }
    }
    fn check(&mut self, udf: &mut UdfReader<DvdBlockDevice>) -> Result<()> {
        match udf.device_mut().media_generation() {
            Ok(generation) => {
                self.bind(generation, udf.device_mut().block_count());
                Ok(())
            }
            Err(error) => {
                self.clear();
                Err(error.into())
            }
        }
    }
    pub(crate) fn load(
        &mut self,
        udf: &mut UdfReader<DvdBlockDevice>,
        set: u8,
    ) -> Result<Arc<[u8]>> {
        self.check(udf)?;
        if let Some((_, bytes)) = self.ifos.iter().find(|(key, _)| *key == set) {
            dvd_p4_host::diagnostics::log(format_args!("metadata IFO hit set={set}"));
            return Ok(Arc::clone(bytes));
        }
        let name = if set == 0 {
            "VIDEO_TS.IFO".into()
        } else {
            format!("VTS_{set:02}_0.IFO")
        };
        let result = read_ifo(udf, &name);
        let bytes: Arc<[u8]> = match result {
            Ok(bytes) => bytes.into(),
            Err(error) => {
                self.clear();
                return Err(error);
            }
        };
        self.check(udf)?;
        if self.retained + bytes.len() > IFO_LIMIT {
            return Err("IFO metadata exceeds 32 MiB".into());
        }
        self.retained += bytes.len();
        self.ifos.push((set, Arc::clone(&bytes)));
        dvd_p4_host::diagnostics::log(format_args!(
            "metadata IFO miss set={set} bytes={}",
            bytes.len()
        ));
        Ok(bytes)
    }
    pub(crate) fn files(
        &mut self,
        udf: &mut UdfReader<DvdBlockDevice>,
        domain: Domain,
    ) -> Result<Vec<UdfFile>> {
        self.check(udf)?;
        if let Some((_, files)) = self.vobs.iter().find(|(key, _)| *key == domain) {
            dvd_p4_host::diagnostics::log(format_args!("metadata VOB hit domain={domain:?}"));
            return Ok(files.clone());
        }
        let result = (|| {
            if let Domain::Title(n) = domain {
                vob_files(udf, n)
            } else {
                let name = vob_route::menu_vob_name(domain).expect("menu VOB name");
                let file = udf
                    .find(&["VIDEO_TS", &name])
                    .map_err(|e| io::Error::other(format!("{e:?}")))?;
                if !vob_route::valid_file(file.information_length, file.is_directory()) {
                    return Err("invalid menu VOB file".into());
                }
                Ok(vec![file])
            }
        })();
        let files = match result {
            Ok(files) => files,
            Err(error) => {
                self.clear();
                return Err(error);
            }
        };
        self.check(udf)?;
        self.vobs.push((domain, files.clone()));
        dvd_p4_host::diagnostics::log(format_args!("metadata VOB miss domain={domain:?}"));
        Ok(files)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires generated DVDP4_METADATA_ISO"]
    fn lazy_navigation_and_decoder_share_retained_ifos_and_vob_extents() {
        let path = std::env::var_os("DVDP4_METADATA_ISO").expect("set DVDP4_METADATA_ISO");
        let source = dvd_p4_host::drive::DriveSpec::Image(path.into());
        let (mut nav, mut udf) =
            crate::dvd_navigation::Navigator::open_source_with_progress(&source, |_| {}).unwrap();
        assert_eq!(
            nav.metadata
                .lock()
                .unwrap()
                .ifos
                .iter()
                .map(|(set, _)| *set)
                .collect::<Vec<_>>(),
            [0]
        );
        nav.title(false, 1, 1).unwrap();
        let Domain::Title(set) = nav.position.domain else {
            panic!("title expected")
        };
        let mut cache = nav.metadata.lock().unwrap();
        assert_eq!(
            cache.ifos.iter().map(|(set, _)| *set).collect::<Vec<_>>(),
            [0, set]
        );
        let from_nav = cache.ifos[1].1.clone();
        assert!(Arc::ptr_eq(&from_nav, &cache.load(&mut udf, set).unwrap()));
        let files = cache.files(&mut udf, Domain::Title(set)).unwrap();
        let repeated = cache.files(&mut udf, Domain::Title(set)).unwrap();
        assert_eq!(files.len(), repeated.len());
        assert_eq!(files[0].first_lba, repeated[0].first_lba);
        assert_eq!(cache.vobs.len(), 1);
        assert_eq!(cache.ifos.len(), 2);
    }

    #[test]
    fn media_identity_invalidates_all_entries_but_preserves_live_metadata() {
        let mut cache = Cache::default();
        cache.bind(1, Some(100));
        let bytes: Arc<[u8]> = vec![1, 2, 3].into();
        cache.ifos.push((1, bytes.clone()));
        cache.retained = 3;
        cache.vobs.push((Domain::Title(1), vec![]));
        cache.bind(1, Some(100));
        assert_eq!(cache.ifos.len(), 1);
        cache.bind(2, Some(100));
        assert!(cache.ifos.is_empty());
        assert!(cache.vobs.is_empty());
        cache.ifos.push((1, bytes.clone()));
        cache.retained = 3;
        cache.bind(2, Some(101));
        assert!(cache.ifos.is_empty());
        assert_eq!(cache.retained, 0);
        assert_eq!(&*bytes, &[1, 2, 3]);
    }
}
