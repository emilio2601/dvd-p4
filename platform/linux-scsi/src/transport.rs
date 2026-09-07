use std::path::{Path, PathBuf};

use dvd_p4_mmc::{MmcCompletion, MmcRequest, MmcTransport};

use crate::{BsgTransport, LinuxScsiError, SgTransport};

/// Linux userspace SCSI ABI selected for a device node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxScsiAbi {
    /// BSG v4 through `/dev/bsg/*`.
    BsgV4,
    /// SG v3 through `/dev/sg*` or `/dev/sr*`.
    SgV3,
}

/// Raw SCSI transport selecting BSG v4 or SG v3 from the resolved device path.
#[derive(Debug)]
pub enum LinuxScsiTransport {
    /// BSG v4 backend.
    Bsg(BsgTransport),
    /// SG v3 backend.
    Sg(SgTransport),
}

impl LinuxScsiTransport {
    /// Opens a Linux SCSI device, resolving symlinks before selecting its ABI.
    ///
    /// `/dev/bsg/*` selects BSG v4. Every other path selects SG v3, including
    /// the conventional `/dev/sg*`, `/dev/sr*`, and symlinks to those nodes.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from resolving or opening the path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LinuxScsiError> {
        let resolved = std::fs::canonicalize(path)?;
        let abi = abi_for_resolved_path(&resolved);
        Self::open_with_abi(resolved, abi)
    }

    /// Opens a device with an explicitly selected Linux SCSI ABI.
    ///
    /// # Errors
    ///
    /// Returns the operating-system error from opening the path.
    pub fn open_with_abi(
        path: impl AsRef<Path>,
        abi: LinuxScsiAbi,
    ) -> Result<Self, LinuxScsiError> {
        match abi {
            LinuxScsiAbi::BsgV4 => BsgTransport::open(path).map(Self::Bsg),
            LinuxScsiAbi::SgV3 => SgTransport::open(path).map(Self::Sg),
        }
    }

    /// Reports the selected Linux SCSI ABI.
    #[must_use]
    pub const fn abi(&self) -> LinuxScsiAbi {
        match self {
            Self::Bsg(_) => LinuxScsiAbi::BsgV4,
            Self::Sg(_) => LinuxScsiAbi::SgV3,
        }
    }
}

impl MmcTransport for LinuxScsiTransport {
    type Error = LinuxScsiError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        match self {
            Self::Bsg(transport) => transport.execute(request, data),
            Self::Sg(transport) => transport.execute(request, data),
        }
    }
}

fn abi_for_resolved_path(path: &Path) -> LinuxScsiAbi {
    if path.starts_with(PathBuf::from("/dev/bsg")) {
        LinuxScsiAbi::BsgV4
    } else {
        LinuxScsiAbi::SgV3
    }
}

#[cfg(test)]
mod tests {
    use super::{LinuxScsiAbi, abi_for_resolved_path};
    use std::path::Path;

    #[test]
    fn resolved_bsg_paths_select_v4() {
        assert_eq!(
            abi_for_resolved_path(Path::new("/dev/bsg/1:0:0:0")),
            LinuxScsiAbi::BsgV4
        );
    }

    #[test]
    fn conventional_sg_and_sr_paths_select_v3() {
        assert_eq!(
            abi_for_resolved_path(Path::new("/dev/sg2")),
            LinuxScsiAbi::SgV3
        );
        assert_eq!(
            abi_for_resolved_path(Path::new("/dev/sr0")),
            LinuxScsiAbi::SgV3
        );
    }
}
